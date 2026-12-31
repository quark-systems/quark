import { enc, req } from "./client";

// Project memory (journey J8, quark#29): learnings from finished tasks, reviewed as proposals.
export type MemorySource = "worker" | "coordinator";
export type MemoryProposalState = "triage" | "proposed" | "accepted" | "rejected" | "filed" | "withdrawn";
export interface MemoryEvidence {
  task_id?: string | null; task_title?: string | null; pull_request_url?: string | null; files: string[];
}
/** One file under the Project repo's `memory/`. Hand-written files carry only `id`, `path` and `text`. */
export interface MemoryEntry {
  id: string; project_id: string; path: string; text: string; evidence: MemoryEvidence;
  source?: MemorySource | null; date?: string | null; accepted_at?: string | null; accepted_by?: string | null;
  proposal_id?: string | null; commit?: string | null;
  /** Its key in the Project's Beads memories (`bd remember`), when it was accepted into Beads. */
  beads_key?: string | null;
}
export interface MemoryProposal {
  id: string; project_id: string; text: string; evidence: MemoryEvidence; source: MemorySource;
  state: MemoryProposalState; proposed_at: string; decided_at?: string | null; decided_by?: string | null;
  /** Set once accepted. */
  entry?: MemoryEntry | null;
  /** The issue it was filed as, once filed. */
  issue_id?: string | null;
  /** What accepting does: add a memory, revise the memory `target` to `text`, or forget `target`. */
  change?: MemoryChange;
  target?: string | null;
  /** The memories accepting it moves to the archive, by key. */
  replaces?: string[];
  /** Why the coordinator proposed a revision or a forget. */
  reason?: string | null;
}
export type MemoryChange = "add" | "revise" | "forget";
/** Who should know: this Project (its Beads memories, or `memory/` without Beads), all of the user's
 * Projects (user-level memory), or anyone working in the repo (also asks the coordinator for a PR to AGENTS.md). */
export type MemoryScope = "project" | "user" | "repo";
export interface AcceptMemoryProposal { text?: string | null; decided_by?: string | null; scope?: MemoryScope | null }
export interface RejectMemoryProposal { decided_by?: string | null }
/** Absent fields default: the title to the text's first sentence, the type to `task`, the priority to 2. */
export interface FileMemoryProposal {
  title?: string | null; text?: string | null; issue_type?: string | null; priority?: number | null; decided_by?: string | null;
}
/** A Project repo commit that touched `memory/`, with its diff there. */
export interface MemoryCommit { commit: string; subject: string; author?: string | null; date?: string | null; patch: string }
/** One file of user-level memory (`~/.quark/memory/`), which every Project's coordinator reads. */
export interface UserMemoryEntry {
  id: string; path: string; text: string; evidence: MemoryEvidence; source?: MemorySource | null; date?: string | null;
  /** Where it was promoted from; absent on a hand-written file. */
  project_id?: string | null; project_name?: string | null; entry_id?: string | null; commit?: string | null;
  promoted_at?: string | null; promoted_by?: string | null;
}

/** Rules never fade; facts, gotchas and snapshots do, the last within weeks. */
export type MemoryKind = "rule" | "fact" | "gotcha" | "snapshot";
export interface MemoryDetails {
  kind: MemoryKind; topic: string | null;
  /** 0 to 1: how much it still counts. */
  strength: number;
  valid_from: string; verified_at: string | null; reads: number; last_read: string | null;
  used_in: string[]; replaced: string[];
}
export type MemoryArchiveReason = "superseded" | "merged" | "expired" | "moved_to_docs" | "forgotten";
/** A memory no agent gets any more, kept with its text. */
export interface ArchivedMemory {
  key: string; value: string; kind: MemoryKind; topic: string | null; reason: MemoryArchiveReason;
  superseded_by: string | null; valid_from: string; valid_to: string; reads: number;
}
/** Where the memories stand on the Atlas; x and y run from 0 to 1. */
export interface MemoryMap {
  points: { key: string; x: number; y: number }[];
  topics: { topic: string; memories: number; x: number; y: number }[];
}
export type CurationAction = "supersede" | "merge" | "expire" | "verify" | "graduate" | "charter";
export interface CurationItem {
  id: string; action: CurationAction; keys: string[]; keep: string | null; text: string | null; why: string;
  state: "proposed" | "accepted" | "declined" | "lapsed"; created_at: string; decided_at: string | null; decided_by: string | null;
  /** Who last changed the proposed text, or asked an agent to. */
  edited_by?: string | null;
  /** Whether an agent is revising the text now; absent from a quarkd that cannot change a proposal. */
  revising?: boolean;
  /** Why the last revision by an agent changed nothing. */
  revise_error?: string | null;
}
export interface MemoryCurator {
  enabled: boolean; auto_archive: boolean; running: boolean; last_run: string | null; last_note: string | null;
  charter: { text: string; updated_at: string; updated_by: string } | null;
  items: CurationItem[];
}

export const memoryApi = {
  memoryProposals: (pid: string, state?: MemoryProposalState) =>
    req<MemoryProposal[]>("GET", `/v1/projects/${enc(pid)}/memory/proposals` + (state ? `?state=${state}` : "")),
  /** Commits the entry (edited when `text` is given) to the Project repo and returns the accepted proposal. */
  acceptMemoryProposal: (pid: string, id: string, body: AcceptMemoryProposal = {}) =>
    req<MemoryProposal>("POST", `/v1/projects/${enc(pid)}/memory/proposals/${enc(id)}:accept`, body),
  rejectMemoryProposal: (pid: string, id: string, body: RejectMemoryProposal = {}) =>
    req<MemoryProposal>("POST", `/v1/projects/${enc(pid)}/memory/proposals/${enc(id)}:reject`, body),
  /** Files the proposal as an issue in the Project's Beads database and returns it, closed as filed. */
  fileMemoryProposal: (pid: string, id: string, body: FileMemoryProposal = {}) =>
    req<MemoryProposal>("POST", `/v1/projects/${enc(pid)}/memory/proposals/${enc(id)}:file`, body),
  memory: (pid: string) => req<MemoryEntry[]>("GET", `/v1/projects/${enc(pid)}/memory`),
  /** What an entry's `commit` links to. */
  memoryCommit: (pid: string, commit: string) => req<MemoryCommit>("GET", `/v1/projects/${enc(pid)}/memory/commits/${enc(commit)}`),
  /** Copies the entry into user-level memory; promoting it again returns the same copy. */
  promoteMemoryEntry: (pid: string, entryId: string, promoted_by?: string | null) =>
    req<UserMemoryEntry>("POST", `/v1/projects/${enc(pid)}/memory/${enc(entryId)}:promote`, { promoted_by: promoted_by ?? null }),
  memoryArchive: (pid: string) => req<ArchivedMemory[]>("GET", `/v1/projects/${enc(pid)}/memory/archive`),
  restoreMemory: (pid: string, key: string) => req<void>("POST", `/v1/projects/${enc(pid)}/memory/archive/${enc(key)}/restore`),
  memoryMap: (pid: string) => req<MemoryMap>("GET", `/v1/projects/${enc(pid)}/memory/map`),
  memoryCurator: (pid: string) => req<MemoryCurator>("GET", `/v1/projects/${enc(pid)}/memory/curator`),
  updateMemoryCurator: (pid: string, body: { enabled?: boolean; auto_archive?: boolean }) =>
    req<MemoryCurator>("PATCH", `/v1/projects/${enc(pid)}/memory/curator`, body),
  /** Starts a run in the background; `beads.changed` follows when it is done. */
  runMemoryCurator: (pid: string) => req<MemoryCurator>("POST", `/v1/projects/${enc(pid)}/memory/curator/run`),
  decideCuration: (pid: string, body: { accept?: string[]; decline?: string[] }) =>
    req<MemoryCurator>("POST", `/v1/projects/${enc(pid)}/memory/curator/decide`, body),
  /** Changes a proposed charter's text. */
  editCuration: (pid: string, id: string, text: string) =>
    req<MemoryCurator>("PATCH", `/v1/projects/${enc(pid)}/memory/curator/proposals/${enc(id)}`, { text }),
  /** Has an agent revise a proposed charter in the background; `beads.changed` follows when it is done. */
  reviseCuration: (pid: string, id: string, note: string) =>
    req<MemoryCurator>("POST", `/v1/projects/${enc(pid)}/memory/curator/proposals/${enc(id)}/revise`, { note }),
  /** At most 8 KB; empty removes it. */
  writeMemoryCharter: (pid: string, text: string) => req<MemoryCurator>("PUT", `/v1/projects/${enc(pid)}/memory/charter`, { text }),
  userMemory: () => req<UserMemoryEntry[]>("GET", "/v1/memory"),
};
