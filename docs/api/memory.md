# Memory

Project memory is what a Project has learned: durable facts, traps and the rules its user set. It has three tiers:

1. **What a session starts with.** The standing rules in full and the memories that count most now, one line each, within a fixed budget.
2. **What it can find.** Every memory in force, ranked for the question at hand by `recall`.
3. **The archive.** What was replaced, merged, expired or forgotten, with its text. No session gets it, and nothing is removed from it.

Beads holds the text of the memories in force (`bd memories`). Quark's store holds what Beads has no place for, and the archived texts, in the `memory_book` table (`crates/quarkd/src/store/memory_book.rs`). `crate::memory_book` brings the two together each time memory is read, since agents and people also use `bd` directly.

## How learnings are proposed

A worker reports what a task taught it as a `learned: <text>` status line; `learned [files=a,b]: ...` names the files. Once the task is in review, done or failed, each line becomes a proposal with its task, PR and files as evidence. The coordinator vets it first (`vet_memory`), and proposes facts of its own with `remember`. Only the user accepts a proposal.

A proposal can name memories it takes the place of (`replaces`). Accepting it moves those to the archive, each saying what replaced it.

## How memories age

Each memory has a kind, guessed from its words until someone sets it:

| Kind | Loses half its strength in |
| :--- | :--- |
| `rule` | never |
| `fact` | 45 days |
| `gotcha` | 30 days |
| `snapshot` | 7 days |

`strength = (0.6 + 0.4 × min(1, reads / 8)) × 2^(−age / half-life)`, from the day it was learned or last verified. A rule is always 1. Strength only orders memories: a faded one is still in force and still found.

## How memories are found

`recall` with a `query` scores each memory `0.6 × relevance + 0.3 × strength + 0.1 × recency` (`memory_book::rank`). Relevance is BM25 over single words, so `s1b dev deployment` finds a memory that has the three words apart. Of two that say the same (0.8 alike by words), only the newer is given; standing rules are always all given.

When an [Ollama](https://ollama.com) server on this machine has `nomic-embed-text`, relevance is half the words and half the meaning, and two memories 0.93 alike in meaning count as the same. Quark looks at `http://127.0.0.1:11434`; `QUARK_EMBED_URL` and `QUARK_EMBED_MODEL` name others, and `QUARK_EMBED_URL=off` never asks. Nothing depends on it.

## Who gets what

| Session | Gets |
| :--- | :--- |
| Coordinator, at its start | the rules in full, then the strongest memories, 8 KB in all from the session-start hook, 16 KB in the prompt of a harness without one |
| Coordinator, in a wake | up to 5 memories that share at least two rare words with the wake's items, each not again for two hours |
| Worker, in its brief | up to 12 memories: those that bear on the brief, then the strongest |
| Side chat | the rules, then the strongest memories, each in full, 16 KB in all |

Coordinators and workers search the rest with `recall`; a side chat has no Quark tools. A team Project's sessions get its program office's memories too.

## The charter

A charter is the few rules and facts every session must know before anything else: at most 8 KB of Markdown the user writes, or accepts from the curator. It is the first part of the coordinator's memory layer and of the memory section in each worker's brief. A changed charter restarts an idle coordinator in its conversation, as any change to its prompt does. A team reads its program office's charter before its own.

## The curator

The curator (`crates/quarkd/src/memory_curator.rs`) runs at 3 AM on this machine's clock, or at the next chance when the machine slept, and by day once 15 memories were accepted since. It skips a Project with fewer than 10 memories, and one whose memories are unchanged for less than a week.

It gathers the memories that read alike and the ones that faded, and asks the harness the coordinator uses, in a session of its own that can read the workspace and change nothing, what each needs:

| It proposes | Accepting it |
| :--- | :--- |
| `supersede` | archives the older memories, naming the newer |
| `merge` | gives one memory the combined text and archives the others |
| `expire` | archives a memory that is no longer true |
| `verify` | counts a memory it checked in the workspace as fresh |
| `graduate` | asks the coordinator for a pull request to the repo's docs; the memory stays until that merged and `forget_memory` says where it went |
| `charter` | writes the charter |

A proposed charter can be changed before it is accepted: the user edits its text, or says what to change and the same harness, in a session that can only read, writes a new version. The proposal then waits for the user again. While an agent is revising it (`revising`) it can only be declined; `revise_error` says why a revision came to nothing. The next run leaves a charter the user has worked on (`edited_by`) waiting instead of replacing it, unless the charter in force changed since.

It also fills in the topic of memories that have none. Nothing else changes until the user decides, a change they declined is not proposed again, and standing rules (`quark-rule-…`) are left alone. With `auto_archive` on, `supersede` and `expire` are carried out at once; both can be undone from the archive. When no agent answers, it proposes only near-copies and long-past snapshots.

## Routes

| Route | What it does | Event |
| :--- | :--- | :--- |
| `GET /v1/projects/{id}/memory/proposals` | the proposals, optionally in one `state` | `memory.proposed` |
| `POST .../memory/proposals/{proposal_id}:accept` | keeps it, optionally with edited `text`: in Beads, or as a file under the Project repo's `memory/` while the Project has no Beads database; archives what it `replaces`; tells the coordinator | `memory.accepted` |
| `POST .../memory/proposals/{proposal_id}:reject` | drops it | `memory.rejected` |
| `POST .../memory/proposals/{proposal_id}:file` | files it as an issue instead | `memory.filed` |
| `GET /v1/projects/{id}/beads/memories` | the memories in force, each with its `details`: kind, topic, strength, age, reads | |
| `PATCH .../beads/memories/{key}` | sets a memory's `kind` or `topic` | `beads.changed` |
| `DELETE .../beads/memories/{key}` | archives it as forgotten | `beads.changed` |
| `GET /v1/projects/{id}/memory/archive` | the archived memories, the latest first | |
| `POST .../memory/archive/{key}/restore` | puts one back in force, as it was | `beads.changed` |
| `GET /v1/projects/{id}/memory/map` | where each memory stands on the Atlas: x and y from 0 to 1, topics together and alike ones near each other (`crates/quarkd/src/memory_map.rs`) | |
| `GET /v1/projects/{id}/memory/curator` | the curator's settings, the charter, what it proposes and what was decided of late | |
| `PATCH .../memory/curator` | sets `enabled` or `auto_archive` | |
| `POST .../memory/curator/run` | runs it now, in the background | `beads.changed` when done |
| `POST .../memory/curator/decide` | accepts and declines proposals by id; one whose memories, or charter, changed since the curator read them lapses with `memory_changed` | `beads.changed` |
| `PATCH .../memory/curator/proposals/{item_id}` | changes the `text` of a proposed charter | `beads.changed` |
| `POST .../memory/curator/proposals/{item_id}/revise` | asks an agent to revise a proposed charter as `note` says, in the background | `beads.changed` when done |
| `PUT .../memory/charter` | writes the charter; empty removes it | `beads.changed` |
| `GET /v1/projects/{id}/memory` | the entries in the Project repo's `memory/`, each with the commit that added it | |
| `GET .../memory/commits/{commit}` | shows that commit | |
| `POST /v1/projects/{id}/memory/{entry_id}:promote` | copies an entry into user-level memory | |
| `GET /v1/memory` | lists user-level memory | |

User-level memory lives in `~/.quark/memory/` (`--user-memory` or `QUARK_USER_MEMORY` picks another directory), and every Project's coordinator is told to read it.
