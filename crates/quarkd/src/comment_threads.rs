//! Comment threads: a person comments on a spot in a library artifact (words
//! they selected, or an element they pinned) and Quark answers at once.
//!
//! Each thread is a side chat anchored to the comment (anchor kind
//! [`COMMENT_ANCHOR`]), run by the side chat runner in its own harness
//! session, so threads answer in parallel and one slow answer never blocks
//! another. The harness stays read-only: a change comes back as exact
//! find-and-replace edits, which quarkd applies to the artifact's newest
//! version and commits as a new version tagged with the thread. The person
//! never picks who answers; they press Comment, Reply, Resolve, Undo or
//! Reopen.
//!
//! Threads on different spots run side by side, and an edit made on an
//! older version is applied to the newest one when its words are still
//! there (a rebase), or redone once against the newest version when they
//! are not. A thread on a spot another thread is rewriting waits for it
//! ([`CommentState::Queued`]).

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use quark_systems::{
    Artifact, ArtifactComment, CommentAnchor, CommentEdit, CommentState, SideChat, SideChatAnchor,
    SideChatRole, SideChatState,
};

use crate::artifacts::NewVersion;
use crate::side_chats::{blocking, clip, parse_answer, take_tagged, Res, SideChatError, SideChats};
use crate::store::{MessageExtra, COMMENT_ANCHOR};

/// What every comment thread turn is told, as its system prompt.
pub const THREAD_SYSTEM: &str = "You are Quark, answering a comment thread on an artifact in a \
Quark Project's library. The person selected words or pinned an element in the artifact and \
commented on it. Handle the comment at once:\n\
- If it asks for a change, make it: return edits to the artifact's current text. Keep the change \
to that spot unless the comment asks for more.\n\
- If it is a question, answer it briefly and make no edit.\n\
- If the ask is unclear, or it is a judgment call the person should make, ask one short question \
and make no edit.\n\
You never run commands or edit files yourself: Quark applies your edits as a new version.\n\n\
Reply with one or two plain sentences for the thread: what you changed, the answer, or your \
question. If you changed the artifact, add exactly one block:\n\
<quark-edit>{\"note\":\"what changed, in one line\",\"edits\":[{\"find\":\"exact text from the \
current version\",\"replace\":\"the new text\"}]}</quark-edit>\n\
Each find must appear exactly once in the current version, character for character; include \
enough of the text around the spot to make it unique. Never leave find or replace empty: to \
insert or delete, include neighbouring text in both. Edits apply in order.\n\n\
End every reply with exactly one line:\n\
<quark-meta>{\"needs_you\":false,\"sources\":[{\"kind\":\"artifact|file|web|memory\",\
\"id\":\"its id, path or URL\",\"title\":\"short title\"}]}</quark-meta>\n\
Set needs_you to true when you asked the person a question.";

const EDIT_OPEN: &str = "<quark-edit>";
const EDIT_CLOSE: &str = "</quark-edit>";
/// An artifact's text goes in the prompt up to this size; a larger one is
/// written beside the chat for the harness to read.
const INLINE_MAX: usize = 60_000;
/// Most edits one answer may make.
const MAX_EDITS: usize = 24;
/// Longest text a thread's anchor keeps after its words are rewritten.
const ANCHOR_MAX: usize = 300;

/// The threads holding spots in one artifact: (comment id, its anchor).
type Spots = Vec<(String, Option<CommentAnchor>)>;

/// Comment threads running now.
#[derive(Default)]
pub struct Threads {
    /// The spots being rewritten, by artifact id: (comment id, its anchor).
    spots: Mutex<HashMap<String, Spots>>,
    /// Woken when a spot frees up.
    freed: tokio::sync::Notify,
    /// How to stop each running thread, by comment id.
    running: Mutex<HashMap<String, tokio::task::AbortHandle>>,
    /// One change applied at a time per artifact, by artifact id.
    applying: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Threads {
    fn apply_lock(&self, artifact_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.applying
            .lock()
            .unwrap()
            .entry(artifact_id.to_string())
            .or_default()
            .clone()
    }
}

/// Frees a thread's spot however its turn ends, stopped included.
struct SpotGuard<'a> {
    threads: &'a Threads,
    artifact_id: String,
    comment_id: String,
}

impl Drop for SpotGuard<'_> {
    fn drop(&mut self) {
        if let Some(list) = self
            .threads
            .spots
            .lock()
            .unwrap()
            .get_mut(&self.artifact_id)
        {
            list.retain(|(c, _)| c != &self.comment_id);
        }
        self.threads.freed.notify_waiters();
    }
}

/// Where `anchor` is in `text`: its quote found with the most of its
/// context that still matches.
pub fn locate(text: &str, anchor: &CommentAnchor) -> Option<Range<usize>> {
    let quote = anchor.quote.trim();
    if quote.is_empty() {
        return None;
    }
    let pre = anchor.prefix.as_deref().unwrap_or("");
    let suf = anchor.suffix.as_deref().unwrap_or("");
    for (p, s) in [(pre, suf), (pre, ""), ("", suf), ("", "")] {
        let needle = format!("{p}{quote}{s}");
        if let Some(i) = text.find(&needle) {
            let start = i + p.len();
            return Some(start..start + quote.len());
        }
    }
    None
}

/// Whether two anchors are on the same spot of `text`. A whole-artifact
/// comment, or one whose words are gone, shares no spot.
pub fn same_spot(text: &str, a: Option<&CommentAnchor>, b: Option<&CommentAnchor>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    match (locate(text, a), locate(text, b)) {
        (Some(x), Some(y)) => x.start < y.end && y.start < x.end,
        _ => false,
    }
}

/// `text` with `edits` applied in order. Each `find` must appear exactly
/// once in the text it applies to.
pub fn apply_edits(text: &str, edits: &[CommentEdit]) -> Result<String, String> {
    let mut out = text.to_string();
    for e in edits {
        if e.find.is_empty() {
            return Err("an edit had nothing to find".into());
        }
        match out.matches(e.find.as_str()).count() {
            0 => {
                return Err(format!(
                    "the words {:?} are not in the artifact any more",
                    clip(&e.find, 80)
                ))
            }
            1 => out = out.replacen(e.find.as_str(), &e.replace, 1),
            n => {
                return Err(format!(
                    "the words {:?} appear {n} times; the change needs a unique spot",
                    clip(&e.find, 80)
                ))
            }
        }
    }
    Ok(out)
}

/// The edits that take `edits` back out.
pub fn reverse(edits: &[CommentEdit]) -> Vec<CommentEdit> {
    edits
        .iter()
        .rev()
        .map(|e| CommentEdit {
            find: e.replace.clone(),
            replace: e.find.clone(),
        })
        .collect()
}

/// Where a thread's anchor goes after `edits` rewrote its words: onto the
/// new text, so the thread stays beside what it changed. `None` when the
/// words were not touched.
pub fn moved_anchor(anchor: &CommentAnchor, edits: &[CommentEdit]) -> Option<CommentAnchor> {
    let quote = anchor.quote.trim();
    if quote.is_empty() {
        return None;
    }
    let e = edits
        .iter()
        .find(|e| e.find.contains(quote) || quote.contains(e.find.trim()))?;
    let replace = e.replace.trim();
    if replace.is_empty() {
        return None;
    }
    // Keep the old quote when it survived the edit.
    if replace.contains(quote) {
        return None;
    }
    Some(CommentAnchor {
        quote: clip(replace, ANCHOR_MAX).trim_end_matches('…').to_string(),
        prefix: None,
        suffix: None,
        element: anchor.element.clone(),
    })
}

/// A comment thread's answer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadAnswer {
    /// What the thread shows.
    pub text: String,
    pub extra: MessageExtra,
    /// Quark asked the person something.
    pub needs_you: bool,
    /// What changed, in one line.
    pub note: Option<String>,
    pub edits: Vec<CommentEdit>,
}

/// Reads a comment thread turn's raw answer.
pub fn parse_thread_answer(raw: &str) -> Result<ThreadAnswer, String> {
    #[derive(serde::Deserialize, Default)]
    struct Edit {
        #[serde(default)]
        note: Option<String>,
        #[serde(default)]
        edits: Vec<CommentEdit>,
    }
    let (rest, edit) = take_tagged(raw, EDIT_OPEN, EDIT_CLOSE);
    let edit: Edit = match edit {
        Some(e) => serde_json::from_str(&e)
            .map_err(|err| format!("the change Quark proposed did not parse: {err}"))?,
        None => Edit::default(),
    };
    let needs_you = {
        let (_, meta) = take_tagged(&rest, "<quark-meta>", "</quark-meta>");
        meta.and_then(|m| serde_json::from_str::<serde_json::Value>(&m).ok())
            .and_then(|v| v["needs_you"].as_bool())
            .unwrap_or(false)
    };
    let (text, mut extra) = parse_answer(&rest);
    // Threads take no side chat actions: they answer and edit.
    extra.suggestions.clear();
    extra.follow_ups.clear();
    if edit.edits.len() > MAX_EDITS {
        return Err(format!(
            "Quark proposed {} edits at once; at most {MAX_EDITS}",
            edit.edits.len()
        ));
    }
    let edits: Vec<CommentEdit> = edit
        .edits
        .into_iter()
        .filter(|e| e.find != e.replace)
        .collect();
    Ok(ThreadAnswer {
        text: if text.is_empty() && !edits.is_empty() {
            "Done.".into()
        } else {
            text
        },
        extra,
        needs_you: needs_you && edits.is_empty(),
        note: edit
            .note
            .map(|n| crate::store::side_chat_one_line(&n))
            .filter(|n| !n.is_empty()),
        edits,
    })
}

/// An artifact at its newest version, with its text when it is text.
struct Current {
    artifact: Artifact,
    text: Option<String>,
}

fn is_text(a: &Artifact) -> bool {
    a.mime.starts_with("text/")
        || a.mime == "application/json"
        || a.mime == "image/svg+xml"
        || a.mime.contains("xml")
}

impl SideChats {
    async fn current(&self, project_id: &str, artifact_id: &str) -> Res<Current> {
        let (s, pid, aid) = (
            self.store.clone(),
            project_id.to_string(),
            artifact_id.to_string(),
        );
        blocking(move || {
            let artifact = s.get_artifact(&pid, &aid)?;
            let text = if is_text(&artifact) {
                let v = s.artifact_version(&artifact.id, artifact.current_version)?;
                let project = s.get_project(&pid)?;
                crate::artifacts::read_version(&project, &v)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
            } else {
                None
            };
            Ok(Current { artifact, text })
        })
        .await
    }

    /// Comments on `version` of an artifact and starts its thread: Quark
    /// answers at once.
    pub async fn start_thread(
        self: &Arc<Self>,
        project_id: &str,
        artifact_id: &str,
        version: i64,
        anchor: Option<CommentAnchor>,
        body: &str,
    ) -> Res<ArtifactComment> {
        let body = body.trim().to_string();
        if body.is_empty() {
            return Err(SideChatError::Invalid("the comment is empty".into()));
        }
        let (s, pid, aid) = (
            self.store.clone(),
            project_id.to_string(),
            artifact_id.to_string(),
        );
        let comment = blocking(move || {
            let a = s.get_artifact(&pid, &aid)?;
            s.artifact_version(&a.id, version)?;
            let c = s.add_artifact_comment(&pid, &a.id, version, anchor.as_ref(), &body, "user")?;
            let chat = s.create_side_chat(
                &pid,
                &crate::store::side_chat_one_line(&body),
                Some(&SideChatAnchor {
                    kind: COMMENT_ANCHOR.into(),
                    id: c.id.clone(),
                    title: Some(a.title.clone()),
                }),
                None,
            )?;
            s.add_side_chat_message(
                &chat.id,
                SideChatRole::User,
                &body,
                &MessageExtra::default(),
                None,
            )?;
            s.set_comment_chat(&c.id, &chat.id)
        })
        .await?;
        self.spawn_thread(&comment).await
    }

    /// The person's reply in a thread; a resolved or finished thread
    /// answers again.
    pub async fn reply_thread(
        self: &Arc<Self>,
        project_id: &str,
        comment_id: &str,
        text: &str,
    ) -> Res<ArtifactComment> {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err(SideChatError::Invalid("the reply is empty".into()));
        }
        let c = self.thread(project_id, comment_id).await?;
        if matches!(c.state, CommentState::Working | CommentState::Queued) {
            return Err(SideChatError::Busy(
                "Quark is still on this thread; stop it or wait".into(),
            ));
        }
        let (s, chat) = (self.store.clone(), c.chat_id.clone().unwrap_or_default());
        blocking(move || {
            s.add_side_chat_message(
                &chat,
                SideChatRole::User,
                &text,
                &MessageExtra::default(),
                None,
            )
        })
        .await?;
        self.spawn_thread(&c).await
    }

    /// Stops a working or queued thread. Nothing it had not applied yet
    /// changes; it waits for the person's reply.
    pub async fn stop_thread(&self, project_id: &str, comment_id: &str) -> Res<ArtifactComment> {
        let c = self.thread(project_id, comment_id).await?;
        if !matches!(c.state, CommentState::Working | CommentState::Queued) {
            return Ok(c);
        }
        if let Some(h) = self.threads.running.lock().unwrap().remove(comment_id) {
            h.abort();
        }
        let (s, cid, chat) = (
            self.store.clone(),
            comment_id.to_string(),
            c.chat_id.clone().unwrap_or_default(),
        );
        blocking(move || {
            s.add_side_chat_message(
                &chat,
                SideChatRole::Status,
                "Stopped",
                &MessageExtra::default(),
                None,
            )?;
            s.set_side_chat_state(&chat, SideChatState::Idle, None)?;
            s.set_comment_state(&cid, CommentState::NeedsYou, None)
        })
        .await
    }

    /// Takes a thread's change back out, as a new version.
    pub async fn undo_thread(&self, project_id: &str, comment_id: &str) -> Res<ArtifactComment> {
        let c = self.thread(project_id, comment_id).await?;
        if c.edits.is_empty() || c.edit_version.is_none() {
            return Err(SideChatError::Invalid(
                "this thread has no change to undo".into(),
            ));
        }
        if matches!(c.state, CommentState::Working | CommentState::Queued) {
            return Err(SideChatError::Busy(
                "Quark is still on this thread; stop it or wait".into(),
            ));
        }
        let lock = self.threads.apply_lock(&c.artifact_id);
        let _one = lock.lock().await;
        let cur = self.current(project_id, &c.artifact_id).await?;
        let text = cur.text.ok_or_else(|| {
            SideChatError::Invalid("only a text artifact's changes can be undone".into())
        })?;
        let back = reverse(&c.edits);
        let undone = apply_edits(&text, &back).map_err(|e| {
            SideChatError::Invalid(format!(
                "the change could not be undone: {e}. Reply in the thread to ask Quark instead"
            ))
        })?;
        let n = self
            .publish_change(
                project_id,
                &cur.artifact,
                undone,
                format!("Undid a comment's change: {}", clip(&c.body, 80)),
            )
            .await?;
        let anchor = c.anchor.as_ref().and_then(|a| moved_anchor(a, &back));
        let (s, cid, chat) = (
            self.store.clone(),
            c.id.clone(),
            c.chat_id.clone().unwrap_or_default(),
        );
        blocking(move || {
            s.add_side_chat_message(
                &chat,
                SideChatRole::Status,
                &format!("Undone in v{n}"),
                &MessageExtra::default(),
                None,
            )?;
            s.record_comment_edit(&cid, None, &[], anchor.as_ref())?;
            s.set_comment_state(&cid, CommentState::Done, None)
        })
        .await
    }

    /// A comment thread in `project_id`.
    async fn thread(&self, project_id: &str, comment_id: &str) -> Res<ArtifactComment> {
        let (s, cid) = (self.store.clone(), comment_id.to_string());
        let c = blocking(move || s.artifact_comment(&cid)).await?;
        if c.project_id != project_id {
            return Err(SideChatError::NotFound);
        }
        if !c.is_thread() {
            return Err(SideChatError::Invalid(
                "this comment is not a thread Quark answers".into(),
            ));
        }
        Ok(c)
    }

    /// Marks the thread working and answers it in the background.
    async fn spawn_thread(self: &Arc<Self>, c: &ArtifactComment) -> Res<ArtifactComment> {
        let (s, cid) = (self.store.clone(), c.id.clone());
        let marked =
            blocking(move || s.set_comment_state(&cid, CommentState::Working, None)).await?;
        let me = self.clone();
        let cid = c.id.clone();
        // Registered before the task can finish, so its guard removes it.
        let running = self.threads.running.lock().unwrap();
        let task = tokio::spawn(async move {
            let outcome = me.thread_turn(&cid).await;
            me.threads.running.lock().unwrap().remove(&cid);
            if let Err(e) = outcome {
                me.thread_failed(&cid, &e.to_string()).await;
            }
        });
        let mut running = running;
        running.insert(c.id.clone(), task.abort_handle());
        Ok(marked)
    }

    async fn thread_failed(&self, comment_id: &str, why: &str) {
        let (s, cid, why) = (self.store.clone(), comment_id.to_string(), why.to_string());
        let r = blocking(move || {
            let c = s.set_comment_state(&cid, CommentState::Failed, Some(&why))?;
            if let Some(chat) = &c.chat_id {
                s.set_side_chat_state(chat, SideChatState::Failed, Some(&why))?;
            }
            Ok(())
        })
        .await;
        if let Err(e) = r {
            tracing::warn!(error = %e, "could not record a comment thread's failure");
        }
    }

    /// Waits for the thread's spot, then answers: one turn, and its change
    /// applied as a new version.
    async fn thread_turn(&self, comment_id: &str) -> Res<()> {
        let (s, cid) = (self.store.clone(), comment_id.to_string());
        let c = blocking(move || s.artifact_comment(&cid)).await?;
        let chat_id = c.chat_id.clone().ok_or(SideChatError::NotFound)?;
        let _spot = self.take_spot(&c).await?;
        let lock = self.turn_lock(&chat_id);
        let _turn = lock.lock().await;
        let (s, chat) = (self.store.clone(), chat_id.clone());
        let (chat, last) = blocking(move || {
            s.set_side_chat_state(&chat, SideChatState::Busy, None)?;
            let last = s
                .side_chat_messages(&chat)?
                .into_iter()
                .rev()
                .find(|m| m.role == SideChatRole::User)
                .map(|m| m.text)
                .unwrap_or_default();
            Ok((s.side_chat(&chat)?, last))
        })
        .await?;
        let mut redo: Option<String> = None;
        for attempt in 0..2 {
            let cur = self.current(&c.project_id, &c.artifact_id).await?;
            let based_on = cur.artifact.current_version;
            let prompt = self
                .thread_prompt(
                    &chat,
                    &c,
                    &cur,
                    redo.as_deref().unwrap_or(&last),
                    redo.is_some(),
                )
                .await?;
            let (s, cid) = (self.store.clone(), chat.id.clone());
            let session = blocking(move || s.side_chat_session(&cid)).await?;
            let raw = self.run(&chat, &session, prompt, THREAD_SYSTEM).await?;
            let ans = parse_thread_answer(&raw).map_err(SideChatError::Failed)?;
            let (s, cid, text, extra) = (
                self.store.clone(),
                chat.id.clone(),
                ans.text.clone(),
                ans.extra.clone(),
            );
            blocking(move || {
                s.add_side_chat_message(&cid, SideChatRole::Assistant, &text, &extra, None)
            })
            .await?;
            if ans.edits.is_empty() || cur.text.is_none() {
                let state = if ans.needs_you {
                    CommentState::NeedsYou
                } else {
                    CommentState::Done
                };
                return self.settle(&c.id, &chat.id, state, None).await;
            }
            match self.apply(&c, &ans).await {
                Ok(n) => {
                    return self
                        .settle(
                            &c.id,
                            &chat.id,
                            CommentState::Done,
                            Some(format!("Changed in v{n}")),
                        )
                        .await
                }
                Err(Apply::Moved(why)) if attempt == 0 => {
                    let now = self
                        .current(&c.project_id, &c.artifact_id)
                        .await?
                        .artifact
                        .current_version;
                    if now == based_on {
                        return self
                            .settle(
                                &c.id,
                                &chat.id,
                                CommentState::NeedsYou,
                                Some(format!("Could not apply the change: {why}")),
                            )
                            .await;
                    }
                    redo = Some(format!(
                        "The artifact changed while you worked ({why}); it is now version {now}. \
Make your change again against this version."
                    ));
                }
                Err(Apply::Moved(why)) => {
                    return self
                        .settle(
                            &c.id,
                            &chat.id,
                            CommentState::NeedsYou,
                            Some(format!("Could not apply the change: {why}")),
                        )
                        .await
                }
                Err(Apply::Failed(e)) => return Err(e),
            }
        }
        Ok(())
    }

    /// Ends a turn: the thread's state, a status line, the chat idle.
    async fn settle(
        &self,
        comment_id: &str,
        chat_id: &str,
        state: CommentState,
        status: Option<String>,
    ) -> Res<()> {
        let (s, cid, chat) = (
            self.store.clone(),
            comment_id.to_string(),
            chat_id.to_string(),
        );
        blocking(move || {
            if let Some(line) = &status {
                s.add_side_chat_message(
                    &chat,
                    SideChatRole::Status,
                    line,
                    &MessageExtra::default(),
                    None,
                )?;
            }
            s.set_side_chat_state(&chat, SideChatState::Idle, None)?;
            s.set_comment_state(&cid, state, None)?;
            Ok(())
        })
        .await
    }

    /// Waits until no other thread is rewriting this thread's spot, then
    /// holds it.
    async fn take_spot(&self, c: &ArtifactComment) -> Res<SpotGuard<'_>> {
        let mut queued = false;
        loop {
            let freed = self.threads.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            let text = match &c.anchor {
                Some(_) => self
                    .current(&c.project_id, &c.artifact_id)
                    .await
                    .ok()
                    .and_then(|cur| cur.text),
                None => None,
            };
            let taken = {
                let mut spots = self.threads.spots.lock().unwrap();
                let list = spots.entry(c.artifact_id.clone()).or_default();
                let busy = text.as_deref().is_some_and(|t| {
                    list.iter()
                        .any(|(id, a)| id != &c.id && same_spot(t, a.as_ref(), c.anchor.as_ref()))
                });
                if !busy {
                    list.retain(|(id, _)| id != &c.id);
                    list.push((c.id.clone(), c.anchor.clone()));
                }
                !busy
            };
            if taken {
                if queued {
                    let (s, cid) = (self.store.clone(), c.id.clone());
                    blocking(move || s.set_comment_state(&cid, CommentState::Working, None))
                        .await?;
                }
                return Ok(SpotGuard {
                    threads: &self.threads,
                    artifact_id: c.artifact_id.clone(),
                    comment_id: c.id.clone(),
                });
            }
            if !queued {
                queued = true;
                let (s, cid) = (self.store.clone(), c.id.clone());
                blocking(move || s.set_comment_state(&cid, CommentState::Queued, None)).await?;
            }
            freed.await;
        }
    }

    /// The turn's prompt: the first is seeded with the Project, the
    /// artifact and the spot; later ones carry the artifact as it is now.
    async fn thread_prompt(
        &self,
        chat: &SideChat,
        c: &ArtifactComment,
        cur: &Current,
        said: &str,
        redo: bool,
    ) -> Res<String> {
        let (s, cid) = (self.store.clone(), chat.id.clone());
        let first = blocking(move || s.side_chat_session(&cid))
            .await?
            .session_ref
            .is_none();
        let a = &cur.artifact;
        let mut out = String::new();
        if first {
            out.push_str(&self.seed(chat).await);
            out.push_str(&format!(
                "\n## The artifact\n{} ({:?}, file {}), slug {}{}\n",
                a.title,
                a.kind,
                a.file_name,
                a.slug,
                a.summary
                    .as_deref()
                    .map(|s| format!("\nSummary: {s}"))
                    .unwrap_or_default()
            ));
            if let Some(t) = a.task_id.as_deref() {
                let (s, t) = (self.store.clone(), t.to_string());
                if let Ok(task) = blocking(move || s.get_task(&t)).await {
                    out.push_str(&format!(
                        "Made by the worker on \"{}\" [{}]{}\n",
                        task.title,
                        task.state.as_str(),
                        task.state_note
                            .as_deref()
                            .map(|n| format!(": {}", clip(n, 300)))
                            .unwrap_or_default()
                    ));
                }
            }
            out.push_str("\n## The spot\n");
            match &c.anchor {
                Some(an) => {
                    if let Some(el) = &an.element {
                        out.push_str(&format!("The person pinned the element `{el}`.\n"));
                    }
                    out.push_str(&format!("Quoted: \"{}\"\n", an.quote));
                    if let Some(p) = an.prefix.as_deref().filter(|p| !p.is_empty()) {
                        out.push_str(&format!("Just before it: \"{p}\"\n"));
                    }
                    if let Some(sx) = an.suffix.as_deref().filter(|s| !s.is_empty()) {
                        out.push_str(&format!("Just after it: \"{sx}\"\n"));
                    }
                }
                None => out.push_str("The whole artifact.\n"),
            }
        }
        out.push_str(&format!(
            "\n## The artifact now (version {})\n",
            a.current_version
        ));
        match &cur.text {
            Some(t) if t.len() <= INLINE_MAX => {
                out.push_str(&format!("<artifact>\n{t}\n</artifact>\n"));
            }
            Some(t) => {
                let dir = crate::side_chats::chat_dir(&self.home, &chat.id);
                let path = dir.join(&a.file_name);
                std::fs::create_dir_all(&dir)
                    .and_then(|_| std::fs::write(&path, t))
                    .map_err(|e| SideChatError::Failed(e.to_string()))?;
                out.push_str(&format!(
                    "It is large: read it at {} before you answer. Your edits apply to that text.\n",
                    path.display()
                ));
            }
            None => out
                .push_str("It is not text (an image or a file): answer only, and make no edit.\n"),
        }
        if redo {
            out.push_str(&format!("\n# Quark\n\n{said}\n"));
        } else if first {
            out.push_str(&format!("\n# The person's comment\n\n{said}\n"));
        } else {
            out.push_str(&format!("\n# The person replies\n\n{said}\n"));
        }
        Ok(out)
    }

    /// Applies an answer's edits to the artifact's newest version and
    /// commits them. Returns the new version's number.
    async fn apply(&self, c: &ArtifactComment, ans: &ThreadAnswer) -> Result<i64, Apply> {
        let lock = self.threads.apply_lock(&c.artifact_id);
        let _one = lock.lock().await;
        let cur = self
            .current(&c.project_id, &c.artifact_id)
            .await
            .map_err(Apply::Failed)?;
        let text = cur.text.ok_or_else(|| {
            Apply::Failed(SideChatError::Invalid("the artifact is not text".into()))
        })?;
        let changed = apply_edits(&text, &ans.edits).map_err(Apply::Moved)?;
        let note = ans
            .note
            .clone()
            .unwrap_or_else(|| format!("Comment: {}", clip(&c.body, 80)));
        let n = self
            .publish_change(&c.project_id, &cur.artifact, changed, note)
            .await
            .map_err(Apply::Failed)?;
        let anchor = c.anchor.as_ref().and_then(|a| moved_anchor(a, &ans.edits));
        let (s, cid, edits) = (self.store.clone(), c.id.clone(), ans.edits.clone());
        blocking(move || s.record_comment_edit(&cid, Some(n), &edits, anchor.as_ref()))
            .await
            .map_err(Apply::Failed)?;
        Ok(n)
    }

    async fn publish_change(
        &self,
        project_id: &str,
        a: &Artifact,
        body: String,
        note: String,
    ) -> Res<i64> {
        let changed = crate::artifacts::publish(
            &self.store,
            project_id,
            NewVersion {
                slug: Some(a.slug.clone()),
                note: Some(crate::store::side_chat_one_line(&note)),
                created_by: "coordinator".into(),
                file_name: a.file_name.clone(),
                body: body.into_bytes(),
                base: Some(a.current_version),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| SideChatError::Failed(e.to_string()))?;
        Ok(changed.artifact.current_version)
    }
}

/// Why a change was not applied.
enum Apply {
    /// Its words are not (uniquely) in the newest version.
    Moved(String),
    Failed(SideChatError),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(f: &str, r: &str) -> CommentEdit {
        CommentEdit {
            find: f.into(),
            replace: r.into(),
        }
    }

    fn anchor(q: &str) -> CommentAnchor {
        CommentAnchor {
            quote: q.into(),
            ..Default::default()
        }
    }

    #[test]
    fn edits_apply_once_each_and_undo() {
        let text = "Three screens: list, detail, empty.";
        let edits = [
            edit("Three screens", "Four screens"),
            edit("empty.", "empty, error."),
        ];
        let out = apply_edits(text, &edits).unwrap();
        assert_eq!(out, "Four screens: list, detail, empty, error.");
        assert_eq!(apply_edits(&out, &reverse(&edits)).unwrap(), text);
        assert!(apply_edits(text, &[edit("missing", "x")])
            .unwrap_err()
            .contains("not in the artifact"));
        assert!(apply_edits("a a", &[edit("a", "b")])
            .unwrap_err()
            .contains("2 times"));
        assert!(apply_edits(text, &[edit("", "x")]).is_err());
    }

    #[test]
    fn spots_overlap_only_on_the_same_words() {
        let text = "Show every reason the model gave. Filters take room.";
        let a = anchor("every reason");
        let b = anchor("reason the model");
        let c = anchor("Filters");
        assert!(same_spot(text, Some(&a), Some(&b)));
        assert!(!same_spot(text, Some(&a), Some(&c)));
        assert!(!same_spot(text, None, Some(&c)));
        assert!(!same_spot(text, Some(&anchor("gone")), Some(&c)));
        // Context picks the right one of two.
        let two = "a cat, a cat";
        let second = CommentAnchor {
            quote: "cat".into(),
            prefix: Some(", a ".into()),
            ..Default::default()
        };
        assert_eq!(locate(two, &second), Some(9..12));
    }

    #[test]
    fn a_rewritten_anchor_moves_onto_the_new_words() {
        let a = anchor("every reason");
        let moved = moved_anchor(
            &a,
            &[edit("every reason the model gave", "its top two reasons")],
        )
        .unwrap();
        assert_eq!(moved.quote, "its top two reasons");
        assert!(moved_anchor(&a, &[edit("other words", "x")]).is_none());
        assert!(moved_anchor(&a, &[edit("every reason", "every reason, sorted")]).is_none());
    }

    #[test]
    fn answers_carry_edits_and_questions() {
        let raw = "Trimmed it to the top two.\n<quark-edit>{\"note\":\"Top two reasons\",\"edits\":[{\"find\":\"every reason\",\"replace\":\"top two reasons\"}]}</quark-edit>\n<quark-meta>{\"needs_you\":false,\"sources\":[]}</quark-meta>";
        let a = parse_thread_answer(raw).unwrap();
        assert_eq!(a.text, "Trimmed it to the top two.");
        assert_eq!(a.edits, vec![edit("every reason", "top two reasons")]);
        assert_eq!(a.note.as_deref(), Some("Top two reasons"));
        assert!(!a.needs_you);

        let q = parse_thread_answer(
            "Move it to FinOps anyway?\n<quark-meta>{\"needs_you\":true}</quark-meta>",
        )
        .unwrap();
        assert!(q.needs_you && q.edits.is_empty());
        assert_eq!(q.text, "Move it to FinOps anyway?");

        assert!(parse_thread_answer("x <quark-edit>{nope</quark-edit>").is_err());
    }

    use crate::artifacts::{publish, tests::project_with_repo};
    use crate::side_chats::{AskReply, AskRequest, Asker};
    use async_trait::async_trait;
    use std::time::Duration;

    /// Answers by the comment in the prompt; "slow" waits for `gate`.
    #[derive(Default)]
    struct Scripted {
        gate: tokio::sync::Notify,
        prompts: Mutex<Vec<String>>,
    }

    fn answer(find: &str, replace: &str) -> String {
        format!(
            "Done.\n<quark-edit>{}</quark-edit>\n<quark-meta>{{\"needs_you\":false}}</quark-meta>",
            serde_json::json!({"note": format!("{find} → {replace}"), "edits": [{"find": find, "replace": replace}]})
        )
    }

    #[async_trait]
    impl Asker for Scripted {
        async fn ask(&self, req: AskRequest) -> Result<AskReply, String> {
            assert_eq!(req.system, THREAD_SYSTEM);
            self.prompts.lock().unwrap().push(req.prompt.clone());
            let p = req.prompt;
            let said = p.rsplit("\n# ").next().unwrap_or("").to_string();
            let text = if said.contains("slow") {
                self.gate.notified().await;
                answer("Three screens", "Four screens")
            } else if said.contains("same spot") {
                answer("Four screens", "Five screens")
            } else if said.contains("footer") {
                answer("Footer.", "Footer, with links.")
            } else if said.contains("FinOps") {
                "Move it to FinOps anyway?\n<quark-meta>{\"needs_you\":true}</quark-meta>".into()
            } else {
                "Noted.\n<quark-meta>{}</quark-meta>".into()
            };
            Ok(AskReply {
                text,
                session: Some(format!("s-{}", req.cwd.display())),
            })
        }
    }

    async fn until(store: &crate::store::Store, id: &str, want: CommentState) -> ArtifactComment {
        for _ in 0..400 {
            let c = store.artifact_comment(id).unwrap();
            if c.state == want {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "comment {id} never reached {want:?}: {:?}",
            store.artifact_comment(id).unwrap()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn threads_edit_in_parallel_queue_on_one_spot_and_undo() {
        let dir = tempfile::tempdir().unwrap();
        let (store, pid) = project_with_repo(dir.path());
        let a = publish(
            &store,
            &pid,
            NewVersion {
                title: Some("Wireframes".into()),
                created_by: "coordinator".into(),
                file_name: "wireframes.md".into(),
                body: b"# Wireframes\n\nThree screens and their states.\n\nFooter.\n".to_vec(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .artifact;
        let asker = Arc::new(Scripted::default());
        let chats = Arc::new(SideChats::new(
            store.clone(),
            dir.path().to_path_buf(),
            asker.clone(),
        ));
        let quote = |q: &str| Some(anchor(q));

        // Thread 1 works on "Three screens" and waits; thread 2 on the same
        // words queues; thread 3 on the footer runs beside them.
        let t1 = chats
            .start_thread(
                &pid,
                &a.id,
                1,
                quote("Three screens"),
                "slow: add the error screen",
            )
            .await
            .unwrap();
        assert_eq!(t1.state, CommentState::Working);
        assert!(t1.chat_id.is_some());
        until(&store, &t1.id, CommentState::Working).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let t2 = chats
            .start_thread(
                &pid,
                &a.id,
                1,
                quote("Three screens"),
                "same spot: one more",
            )
            .await
            .unwrap();
        until(&store, &t2.id, CommentState::Queued).await;
        let t3 = chats
            .start_thread(&pid, &a.id, 1, quote("Footer."), "footer needs links")
            .await
            .unwrap();
        let done3 = until(&store, &t3.id, CommentState::Done).await;
        assert_eq!(done3.edit_version, Some(2));
        assert_eq!(
            store.artifact_comment(&t2.id).unwrap().state,
            CommentState::Queued
        );

        // Thread 1 finishes on top of thread 3's version (a rebase), then
        // thread 2 starts on thread 1's words.
        asker.gate.notify_waiters();
        let done1 = until(&store, &t1.id, CommentState::Done).await;
        assert_eq!(done1.edit_version, Some(3));
        assert_eq!(done1.anchor.as_ref().unwrap().quote, "Four screens");
        let done2 = until(&store, &t2.id, CommentState::Done).await;
        assert_eq!(done2.edit_version, Some(4));
        let text = |n: i64| {
            let v = store.artifact_version(&a.id, n).unwrap();
            let p = store.get_project(&pid).unwrap();
            String::from_utf8(crate::artifacts::read_version(&p, &v).unwrap()).unwrap()
        };
        assert_eq!(
            text(4),
            "# Wireframes\n\nFive screens and their states.\n\nFooter, with links.\n"
        );

        // Undo takes thread 3's change out as a new version.
        let undone = chats.undo_thread(&pid, &t3.id).await.unwrap();
        assert_eq!(
            (undone.state, undone.edit_version),
            (CommentState::Done, None)
        );
        assert_eq!(
            text(5),
            "# Wireframes\n\nFive screens and their states.\n\nFooter.\n"
        );
        assert!(chats.undo_thread(&pid, &t3.id).await.is_err());

        // A question waits for the person; a reply answers again.
        let q = chats
            .start_thread(&pid, &a.id, 5, None, "Should this live under FinOps?")
            .await
            .unwrap();
        until(&store, &q.id, CommentState::NeedsYou).await;
        chats
            .reply_thread(&pid, &q.id, "No, keep it")
            .await
            .unwrap();
        until(&store, &q.id, CommentState::Done).await;
        let msgs = store
            .side_chat_messages(q.chat_id.as_deref().unwrap())
            .unwrap();
        let roles: Vec<_> = msgs.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![
                SideChatRole::User,
                SideChatRole::Assistant,
                SideChatRole::User,
                SideChatRole::Assistant
            ]
        );
        // The first turn is seeded with the artifact; a reply carries it as it is now.
        let prompts = asker.prompts.lock().unwrap().clone();
        let last = prompts.last().unwrap();
        assert!(last.contains("version 5") && last.contains("# The person replies"));
        // Thread chats stay out of the Chats list.
        assert!(store.side_chats(&pid, false).unwrap().is_empty());
        assert_eq!(store.artifact_comments(&a.id).unwrap().len(), 4);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stopped_thread_waits_for_the_person() {
        let dir = tempfile::tempdir().unwrap();
        let (store, pid) = project_with_repo(dir.path());
        let a = publish(
            &store,
            &pid,
            NewVersion {
                created_by: "user".into(),
                file_name: "notes.md".into(),
                body: b"Three screens.".to_vec(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .artifact;
        let chats = Arc::new(SideChats::new(
            store.clone(),
            dir.path().to_path_buf(),
            Arc::new(Scripted::default()),
        ));
        let t = chats
            .start_thread(&pid, &a.id, 1, None, "slow")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(chats.reply_thread(&pid, &t.id, "more").await.is_err());
        let stopped = chats.stop_thread(&pid, &t.id).await.unwrap();
        assert_eq!(stopped.state, CommentState::NeedsYou);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(store.get_artifact(&pid, &a.id).unwrap().current_version, 1);
        // Its spot is free again.
        assert!(chats
            .threads
            .spots
            .lock()
            .unwrap()
            .values()
            .all(|v| v.is_empty()));
    }
}
