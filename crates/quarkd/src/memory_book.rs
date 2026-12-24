//! Project memory that ages: which memories count most now, which bear on a
//! piece of work, and what became of the ones no longer in force.
//!
//! Beads holds the text of every memory in force; the store's `memory_book`
//! holds the rest (kind, topic, age, reads, what replaced it) and the text
//! of archived ones, so nothing here ever loses a memory. The two are
//! brought together ([`current`]) whenever memory is read, since agents also
//! write Beads themselves.
//!
//! A memory's strength fades with its age, by its kind, and less the more it
//! is read ([`strength`]); an answer to a question weighs how well a memory
//! fits it, its strength and how recent it is ([`rank`]). Of two that say
//! the same, only the newer is given.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use quark_systems::{
    ArchivedMemory, MemoryArchiveReason, MemoryDetails, MemoryKind, MemoryProposalState,
};
use quark_worker::search::Index;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::beads::{Beads, BeadsError, RULE_KEY_PREFIX};
use crate::store::{BookEntry, Store, StoreError};

/// One change of the book and Beads together at a time, so a sync never
/// sees a memory half archived.
static BOOK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Two memories say the same at this likeness of their words, or of their
/// embeddings. High on purpose: memories of one Project share most of their
/// words, and a missed copy costs a line while a wrong one hides a fact.
pub const SAME_WORDS: f64 = 0.8;
pub const SAME_MEANING: f64 = 0.93;

/// Least likeness of embeddings that makes a memory without a word of the
/// question an answer to it.
const RELATED: f64 = 0.6;

/// Reads at which a memory counts in full.
const FULL_READS: f64 = 8.0;

/// What a memory is, from its key and text. A first guess that a person or
/// the curator can correct; an unclear one is a fact.
pub fn classify(key: &str, text: &str) -> MemoryKind {
    if key.starts_with(RULE_KEY_PREFIX) {
        return MemoryKind::Rule;
    }
    let lower = text.trim().to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if has(&[
        "as of 20",
        "as of today",
        "currently ",
        "at the moment",
        "right now",
        "for now",
        "in progress",
        "still open",
        "not merged yet",
    ]) {
        return MemoryKind::Snapshot;
    }
    let starts = |words: &[&str]| words.iter().any(|w| lower.starts_with(w));
    if starts(&[
        "always ",
        "never ",
        "don't ",
        "do not ",
        "prefer ",
        "the user wants",
        "the user prefers",
        "rule:",
    ]) {
        return MemoryKind::Rule;
    }
    if has(&[
        " fails",
        " breaks",
        " hangs",
        "silently",
        "workaround",
        "work around",
        "gotcha",
        "beware",
        "careful",
        "misleading",
        "even though",
        "flaky",
    ]) {
        return MemoryKind::Gotcha;
    }
    MemoryKind::Fact
}

/// Days in which a memory of `kind` loses half its strength.
fn half_life(kind: MemoryKind) -> Option<f64> {
    match kind {
        MemoryKind::Rule => None,
        MemoryKind::Fact => Some(45.0),
        MemoryKind::Gotcha => Some(30.0),
        MemoryKind::Snapshot => Some(7.0),
    }
}

/// Days since `e` was last known to be true.
pub fn age_days(e: &BookEntry, now: OffsetDateTime) -> f64 {
    let since = [Some(&e.valid_from), e.verified_at.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
        .max();
    since.map_or(0.0, |t| ((now - t).as_seconds_f64() / 86_400.0).max(0.0))
}

/// How much `e` still counts, 0 to 1.
pub fn strength(e: &BookEntry, now: OffsetDateTime) -> f64 {
    let Some(half) = half_life(e.kind) else {
        return 1.0;
    };
    let importance = 0.6 + 0.4 * (f64::from(e.reads) / FULL_READS).min(1.0);
    importance * (-age_days(e, now) / half).exp2()
}

/// How alike two embeddings are (their cosine); `None` unless one model made
/// both.
fn meaning(a: &BookEntry, b: &BookEntry) -> Option<f64> {
    if a.embedding_model != b.embedding_model {
        return None;
    }
    Some(cosine(a.embedding.as_ref()?, b.embedding.as_ref()?))
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

/// Whether two memories say the same.
pub fn same(index: &Index, a: &BookEntry, b: &BookEntry) -> bool {
    index.alike(&a.key, &b.key) >= SAME_WORDS || meaning(a, b).is_some_and(|m| m >= SAME_MEANING)
}

/// The words of `entries`, ready to search.
pub fn words(entries: &[BookEntry]) -> Index {
    Index::new(entries.iter().map(|e| (e.key.as_str(), e.text.as_str())))
}

/// A memory that answers a question.
#[derive(Debug, Clone, Copy)]
pub struct Hit<'a> {
    pub entry: &'a BookEntry,
    pub score: f64,
    /// How many rare words of the question it has.
    pub rare: usize,
}

/// The memories that bear on `query`, best first, without the older of two
/// that say the same. `embedded` is the model and embedding of the query,
/// when the machine has one; without it words alone decide. An empty query
/// gives every memory, the strongest first.
pub fn rank<'a>(
    entries: &'a [BookEntry],
    query: &str,
    embedded: Option<(&str, &[f32])>,
    now: OffsetDateTime,
    limit: usize,
) -> Vec<Hit<'a>> {
    let index = words(entries);
    let mut hits: Vec<Hit> = if query.trim().is_empty() {
        entries
            .iter()
            .map(|entry| Hit {
                entry,
                score: strength(entry, now),
                rare: 0,
            })
            .collect()
    } else {
        let found = index.search(query);
        let best = found.values().map(|m| m.score).fold(0.0, f64::max);
        let near: HashMap<&str, f64> = embedded
            .map(|(model, q)| {
                entries
                    .iter()
                    .filter(|e| e.embedding_model.as_deref() == Some(model))
                    .filter_map(|e| Some((e.key.as_str(), cosine(e.embedding.as_ref()?, q))))
                    .collect()
            })
            .unwrap_or_default();
        // Cosines bunch up high; what tells memories apart is the spread.
        let (lo, hi) = near
            .values()
            .fold((f64::MAX, f64::MIN), |(l, h), v| (l.min(*v), h.max(*v)));
        entries
            .iter()
            .filter_map(|entry| {
                let word = found.get(&entry.key);
                let lexical = word.map_or(0.0, |m| m.score / best);
                let relevance = match near.get(entry.key.as_str()) {
                    Some(&c) if hi > lo => 0.5 * lexical + 0.5 * (c - lo) / (hi - lo),
                    _ => lexical,
                };
                let related = near
                    .get(entry.key.as_str())
                    .is_some_and(|&c| c >= RELATED && c >= lo + 0.7 * (hi - lo));
                if word.is_none() && !related {
                    return None;
                }
                let recency = 1.0 / (1.0 + age_days(entry, now) / 30.0);
                Some(Hit {
                    entry,
                    score: 0.6 * relevance + 0.3 * strength(entry, now) + 0.1 * recency,
                    rare: word.map_or(0, |m| m.rare),
                })
            })
            .collect()
    };
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.entry.valid_from.cmp(&a.entry.valid_from))
            .then_with(|| a.entry.key.cmp(&b.entry.key))
    });
    let mut out: Vec<Hit> = Vec::new();
    for h in hits {
        // Rules are the user's own words: each is always given.
        let twin = out
            .iter_mut()
            .find(|o| !(is_rule(o.entry) && is_rule(h.entry)) && same(&index, o.entry, h.entry));
        if let Some(o) = twin {
            if is_rule(h.entry) || (!is_rule(o.entry) && newer(h.entry, o.entry)) {
                o.entry = h.entry;
            }
        } else if out.len() < limit {
            out.push(h);
        }
    }
    out
}

/// A standing rule that follows a decision of the user's.
fn is_rule(e: &BookEntry) -> bool {
    e.key.starts_with(RULE_KEY_PREFIX)
}

pub fn newer(a: &BookEntry, b: &BookEntry) -> bool {
    a.valid_from > b.valid_from
}

/// Brings the Project's book up to `live`, what Beads holds now, and gives
/// its entries in force. The caller holds [`BOOK`].
fn sync(
    store: &Store,
    project_id: &str,
    live: &BTreeMap<String, String>,
) -> Result<Vec<BookEntry>, StoreError> {
    // Since when an accepted one is true: when it was learned.
    let learned: HashMap<String, String> = store
        .list_memory_proposals(project_id, Some(MemoryProposalState::Accepted))?
        .into_iter()
        .filter_map(|p| p.entry)
        .filter_map(|e| Some((e.beads_key?, e.date.or(e.accepted_at)?)))
        .collect();
    store.sync_memory_book(project_id, live, |key, text| {
        (classify(key, text), learned.get(key).cloned())
    })?;
    Ok(store
        .memory_book(project_id)?
        .into_iter()
        .filter(|e| e.archived.is_none())
        .collect())
}

/// The Project's memories in force, as Beads has them now, with what the
/// book knows of each.
pub async fn current(
    store: &Store,
    bd: &Path,
    home: &Path,
    project_id: &str,
) -> quark_core::Result<Vec<BookEntry>> {
    let _one = BOOK.lock().await;
    let live = crate::beads::read_memories(bd, home, project_id).await?;
    sync(store, project_id, &live).map_err(|e| quark_core::CoreError::Backend(e.to_string()))
}

/// What the API says of an entry beside its text. `replaced` is
/// [`replaced_by`] of the Project's book.
pub fn details(
    e: &BookEntry,
    replaced: &HashMap<String, Vec<String>>,
    now: OffsetDateTime,
) -> MemoryDetails {
    MemoryDetails {
        kind: e.kind,
        topic: e.topic.clone(),
        strength: (strength(e, now) * 1000.0).round() / 1000.0,
        valid_from: e.valid_from.clone(),
        verified_at: e.verified_at.clone(),
        reads: e.reads,
        last_read: e.last_read.clone(),
        used_in: e.used_in.clone(),
        replaced: replaced.get(&e.key).cloned().unwrap_or_default(),
    }
}

/// The archived memories each memory took the place of.
pub fn replaced_by(book: &[BookEntry]) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for e in book {
        if let (Some(_), Some(by)) = (&e.archived, &e.superseded_by) {
            out.entry(by.clone()).or_default().push(e.key.clone());
        }
    }
    out
}

/// The Project's archived memories, the latest first.
pub fn archive(store: &Store, project_id: &str) -> Result<Vec<ArchivedMemory>, StoreError> {
    let mut out: Vec<ArchivedMemory> = store
        .memory_book(project_id)?
        .into_iter()
        .filter_map(|e| {
            Some(ArchivedMemory {
                reason: e.archived?,
                valid_to: e.valid_to.unwrap_or_else(|| e.valid_from.clone()),
                key: e.key,
                value: e.text,
                kind: e.kind,
                topic: e.topic,
                superseded_by: e.superseded_by,
                valid_from: e.valid_from,
                reads: e.reads,
            })
        })
        .collect();
    out.sort_by(|a, b| b.valid_to.cmp(&a.valid_to).then_with(|| a.key.cmp(&b.key)));
    Ok(out)
}

fn stored(e: StoreError) -> BeadsError {
    match e {
        StoreError::NotFound => BeadsError::NotFound("no such memory".into()),
        e => BeadsError::Unavailable(e.to_string()),
    }
}

/// Takes a memory out of force and keeps it in the archive: its text stays
/// in the book, and Beads forgets it so no session gets it.
pub async fn put_away(
    beads: &Beads,
    store: &Store,
    home: &Path,
    project_id: &str,
    key: &str,
    reason: MemoryArchiveReason,
    superseded_by: Option<&str>,
) -> Result<(), BeadsError> {
    let _one = BOOK.lock().await;
    let live = beads.raw_memories(home, project_id).await?;
    if !live.contains_key(key) {
        return Err(BeadsError::NotFound(format!("no memory {key}")));
    }
    sync(store, project_id, &live).map_err(stored)?;
    store
        .archive_memory(project_id, key, reason, superseded_by)
        .map_err(stored)?;
    if let Err(e) = beads.forget(store, home, project_id, key).await {
        // Still in Beads, so still in force.
        store.unarchive_memory(project_id, key).map_err(stored)?;
        return Err(e);
    }
    Ok(())
}

/// Puts an archived memory back in force, as it was.
pub async fn restore(
    beads: &Beads,
    store: &Store,
    home: &Path,
    project_id: &str,
    key: &str,
) -> Result<(), BeadsError> {
    let _one = BOOK.lock().await;
    let entry = store
        .memory_book(project_id)
        .map_err(stored)?
        .into_iter()
        .find(|e| e.key == key && e.archived.is_some())
        .ok_or_else(|| BeadsError::NotFound(format!("no archived memory {key}")))?;
    beads
        .put_memory(store, home, project_id, key, &entry.text)
        .await?;
    store.unarchive_memory(project_id, key).map_err(stored)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A `bd` that keeps `project`'s memories as files, and the home it
    /// keeps them in.
    pub(crate) fn fake_bd(home: &Path, project: &str, memories: &[(&str, &str)]) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bd = home.join("bd");
        std::fs::write(
            &bd,
            r#"#!/bin/sh
case "$1" in
memories)
  s=
  printf '{'
  for f in mem/*; do
    [ -f "$f" ] || continue
    printf '%s"%s":"%s"' "$s" "$(basename "$f")" "$(cat "$f")"
    s=,
  done
  echo '}'
  ;;
remember) printf '%s' "$5" > "mem/$3" ;;
forget) rm "mem/$2" ;;
dolt) ;;
*) exit 1 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bd, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = crate::beads::dir_of(home, project);
        std::fs::create_dir_all(dir.join(".beads")).unwrap();
        std::fs::write(dir.join(".beads/metadata.json"), "{}").unwrap();
        std::fs::create_dir_all(dir.join("mem")).unwrap();
        for (k, v) in memories {
            std::fs::write(dir.join("mem").join(k), v).unwrap();
        }
        bd
    }

    #[tokio::test]
    async fn an_archived_memory_leaves_beads_and_can_come_back() {
        let home = tempfile::tempdir().unwrap();
        let (home, store) = (home.path(), Store::open_in_memory().unwrap());
        let p = store
            .create_project(quark_systems::CreateProject {
                name: "P".into(),
                goal: None,
                workspace_path: None,
                repos: vec![],
                agent_config: None,
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap()
            .id;
        let bd = fake_bd(home, &p, &[("port", "It is 80."), ("port-2", "It is 81.")]);
        let beads = Beads::new(Some(bd.clone()), String::new());
        put_away(
            &beads,
            &store,
            home,
            &p,
            "port",
            MemoryArchiveReason::Superseded,
            Some("port-2"),
        )
        .await
        .unwrap();
        let live = beads.memories(&store, home, &p).await.unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].key, "port-2");
        assert_eq!(live[0].details.as_ref().unwrap().replaced, ["port"]);
        let kept = archive(&store, &p).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].value, "It is 80.");
        assert_eq!(kept[0].reason, MemoryArchiveReason::Superseded);
        assert_eq!(kept[0].superseded_by.as_deref(), Some("port-2"));

        restore(&beads, &store, home, &p, "port").await.unwrap();
        assert!(archive(&store, &p).unwrap().is_empty());
        assert_eq!(current(&store, &bd, home, &p).await.unwrap().len(), 2);
        assert!(matches!(
            restore(&beads, &store, home, &p, "port").await,
            Err(BeadsError::NotFound(_))
        ));
    }

    const NOW: &str = "2026-12-24T00:00:00Z";

    fn now() -> OffsetDateTime {
        OffsetDateTime::parse(NOW, &Rfc3339).unwrap()
    }

    fn entry(key: &str, text: &str, kind: MemoryKind, from: &str) -> BookEntry {
        BookEntry {
            key: key.into(),
            text: text.into(),
            kind,
            kind_set: false,
            topic: None,
            valid_from: format!("{from}T00:00:00Z"),
            valid_to: None,
            archived: None,
            superseded_by: None,
            verified_at: None,
            reads: 0,
            last_read: None,
            used_in: vec![],
            embedding: None,
            embedding_model: None,
        }
    }

    fn keys(hits: &[Hit]) -> Vec<String> {
        hits.iter().map(|h| h.entry.key.clone()).collect()
    }

    #[test]
    fn strength_fades_by_kind_and_reading_slows_it() {
        let at = |kind, from| strength(&entry("k", "t", kind, from), now());
        assert_eq!(at(MemoryKind::Rule, "2020-01-01"), 1.0);
        assert!((at(MemoryKind::Fact, "2026-12-24") - 0.6).abs() < 1e-9);
        assert!((at(MemoryKind::Snapshot, "2026-12-17") - 0.3).abs() < 1e-9);
        assert!((at(MemoryKind::Gotcha, "2026-11-24") - 0.3).abs() < 1e-9);
        let mut read = entry("k", "t", MemoryKind::Fact, "2026-12-24");
        read.reads = 80;
        assert!((strength(&read, now()) - 1.0).abs() < 1e-9);
        // Checked again since: as fresh as that day.
        let mut old = entry("k", "t", MemoryKind::Fact, "2026-01-01");
        old.verified_at = Some(NOW.into());
        assert!((strength(&old, now()) - 0.6).abs() < 1e-9);
    }

    #[test]
    fn a_question_finds_the_fitting_and_the_newer_of_two_copies() {
        let deploy = "The dev stack deploys to S1b with cdk from the platform worktree.";
        let entries = [
            entry("deploy-old", deploy, MemoryKind::Fact, "2026-10-01"),
            entry("deploy", deploy, MemoryKind::Fact, "2026-12-01"),
            entry(
                "lint",
                "Run clippy with all targets before pushing.",
                MemoryKind::Fact,
                "2026-12-20",
            ),
        ];
        let hits = rank(&entries, "deploy the dev stack", None, now(), 10);
        assert_eq!(keys(&hits), ["deploy"]);
        assert!(rank(&entries, "helicopter", None, now(), 10).is_empty());
        // With nothing asked: the strongest first.
        assert_eq!(
            keys(&rank(&entries, "", None, now(), 10)),
            ["lint", "deploy"]
        );
        assert_eq!(rank(&entries, "", None, now(), 1).len(), 1);
    }

    #[test]
    fn embeddings_find_what_words_miss() {
        let with = |mut e: BookEntry, v: [f32; 3]| {
            e.embedding = Some(v.to_vec());
            e.embedding_model = Some("m".into());
            e
        };
        let entries = [
            with(
                entry(
                    "a",
                    "Postgres listens on 5433.",
                    MemoryKind::Fact,
                    "2026-12-01",
                ),
                [1.0, 0.1, 0.0],
            ),
            with(
                entry("b", "Icons need flex none.", MemoryKind::Fact, "2026-12-01"),
                [0.0, 0.1, 1.0],
            ),
        ];
        let q = [0.9f32, 0.2, 0.0];
        let hits = rank(&entries, "database port", Some(("m", &q)), now(), 10);
        assert_eq!(keys(&hits), ["a"]);
        // Another model's embeddings say nothing here.
        assert!(rank(&entries, "database port", Some(("n", &q)), now(), 10).is_empty());
    }

    #[test]
    fn every_standing_rule_is_given_even_when_two_read_alike() {
        let text = "Merge your own pull requests once CI is green.";
        let entries = [
            entry("quark-rule-a", text, MemoryKind::Rule, "2026-10-01"),
            entry("quark-rule-b", text, MemoryKind::Rule, "2026-12-01"),
            entry("merge", text, MemoryKind::Fact, "2026-12-20"),
        ];
        assert_eq!(
            keys(&rank(&entries, "", None, now(), 10)),
            ["quark-rule-b", "quark-rule-a"]
        );
    }

    #[test]
    fn kinds_are_guessed_from_the_words() {
        assert_eq!(classify("quark-rule-x", "anything"), MemoryKind::Rule);
        assert_eq!(classify("a", "Never push to main."), MemoryKind::Rule);
        assert_eq!(
            classify("a", "As of 2026-12-01 the pool has 8 slots."),
            MemoryKind::Snapshot
        );
        assert_eq!(
            classify("a", "The build silently skips tests without tmux."),
            MemoryKind::Gotcha
        );
        assert_eq!(classify("a", "The API listens on 4111."), MemoryKind::Fact);
    }
}
