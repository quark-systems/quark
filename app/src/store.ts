// App state fed by REST snapshots plus the event stream. Every event is applied through
// `applyEvent`, a pure function, so replays after a reconnect are idempotent.
import { useMemo, useSyncExternalStore } from "react";
import {
  Account, AccountQuotaChanged, api, ApiError, Artifact, ArtifactChanged, ArtifactComment, apiMismatch, BeadsStatus, Capabilities, ConnectionKind, connectionId, connectionKind, CheckUpdated, Collection, DaemonEvent, Decision, DispatchRecord, Health, IssueDraft, MemoryProposal, needsCode, NotAvailable, Notice, Preferences, Project, PullRequest,
  beginSignin, COMMENT_THREAD_ANCHOR, currentSignin, ISSUE_DRAFT_ANCHOR, OutboxMessage, ReviewUpdated, setAuthExpiredHandler, setSavingHandler, setWorkspaceAsleepHandler, SideChat, SigninMovedError, signinMovedSince, socketTo, StandingRule, Task, TerminalOutput, TranscriptEntry, TranscriptItem, TRANSCRIPT_PAGE, WorkspaceAsleepError,
} from "./api";
import { checkWebSession, setUnknownWebSessionHandler } from "./webSession";

export interface AppState {
  connected: boolean;
  asleep: boolean;
  /** A snapshot of the Cluster is being saved: it is away for some seconds, and what is sent now waits for it. */
  saving: boolean;
  authExpired: boolean;
  /** Raised whenever a sign-in here ends or begins again (markAuthExpired, start). Pages keyed on it remount. */
  authEpoch: number;
  /** Raised when a new sign-in begins here. Unlike `authEpoch`, `start()` does not raise it when the
   *  caller knows the sign-in is the same one (a wake, a restore, a retry after a lost connection);
   *  a sign-in that had ended always counts as new. RouteView and module caches key on it. */
  signinEpoch: number;
  /** With `authExpired`: this device signs in with a code from `quarkd pair`. */
  codeNeeded: boolean;
  instanceId: string | null;
  lastSeq: number;
  error: string | null;
  health: Health | null;
  projects: Record<string, Project>;
  tasks: Record<string, Task>;
  /** The review loop's reviewers by id. On no list; a round links to its own. Read either kind with `taskOf`. */
  reviewers: Record<string, Task>;
  decisions: Record<string, Decision>;
  /** Standing rules by id, revoked ones included, so the log can show what each decision was decided under. */
  rules: Record<string, StandingRule>;
  /** Memory proposals across Projects by id, in every state. */
  memoryProposals: Record<string, MemoryProposal>;
  /** Library artifacts across Projects by id; archived ones only once something changed them. */
  artifacts: Record<string, Artifact>;
  /** Comments by artifact id, oldest first. Absent until loaded. */
  artifactComments: Record<string, ArtifactComment[]>;
  /** Coordinator transcripts by coordinator id (= Project id). Absent until loaded. */
  chat: Record<string, TranscriptItem[]>;
  /** Messages sent to each coordinator, by coordinator id then message id, as the daemon last reported them. Absent until loaded. */
  outbox: Record<string, Record<string, OutboxMessage>>;
  /** Worker transcripts by task id. Absent until loaded. */
  transcripts: Record<string, TranscriptItem[]>;
  /** Count of `task.event` events per task, so views can refetch what a task changed. */
  taskActivity: Record<string, number>;
  /** Dispatch records by task id, oldest first. Absent until loaded. */
  dispatch: Record<string, DispatchRecord[]>;
  /** PR center: pull requests across Projects by id. */
  pullRequests: Record<string, PullRequest>;
  /** Whether the daemon serves the PR center; null until the first load answers. */
  prsAvailable: boolean | null;
  /** Count of `pr.updated`, `check.updated`, `review.updated` and `comment.updated` events per PR, so views can refetch it. */
  prActivity: Record<string, number>;
  /** Merges started from the app, by PR id: running, or how the last one ended. Outlives the PR view. */
  merges: Record<string, MergeAttempt>;
  /** Accounts per harness by id, in the daemon's order (`order`). */
  accounts: Record<string, Account>;
  accountOrder: string[];
  /** Whether the daemon serves accounts; null until the first load answers. */
  accountsAvailable: boolean | null;
  /** Collections in the daemon's order, each with its projects in theirs. */
  collections: Collection[];
  /** Whether the daemon serves collections; null until the first load answers. */
  collectionsAvailable: boolean | null;
  /** App-wide preferences from the daemon, so every client it serves opens the same way.
   *  An older daemon serves none, and these stay at their defaults. */
  preferences: Preferences;
  /** Each Project's Beads database, by Project id. Absent until loaded. */
  beads: Record<string, BeadsStatus>;
  /** Count of `beads.changed` events per Project, so views can refetch its issues and memories. */
  beadsActivity: Record<string, number>;
  /** New issue side chats by draft id, in every state. */
  issueDrafts: Record<string, IssueDraft>;
  /** Text to start a New issue side chat with when the Issues tab opens ("Turn into an issue" on Memory). */
  issueSeed: { project_id: string; text: string } | null;
  /** What the automation engine told you since the app connected, oldest first, the last `NOTICES_KEPT`. */
  notices: (Notice & { seq: number; ts: string })[];
  /** Side chats by id, archived ones included, for the Projects whose chats were loaded (`sideChatsLoaded`). */
  sideChats: Record<string, SideChat>;
  sideChatsLoaded: Record<string, boolean>;
  /** Count of `side_chat.updated` events per side chat, so an open one refetches its messages. */
  sideChatActivity: Record<string, number>;
}

export const NOTICES_KEPT = 50;

export const initialState: AppState = {
  connected: false, asleep: false, saving: false, authExpired: false, authEpoch: 0, signinEpoch: 0, codeNeeded: false, instanceId: null, lastSeq: 0, error: null, health: null,
  projects: {}, tasks: {}, reviewers: {}, decisions: {}, rules: {}, memoryProposals: {}, artifacts: {}, artifactComments: {}, chat: {}, outbox: {}, transcripts: {}, taskActivity: {}, dispatch: {},
  pullRequests: {}, prsAvailable: null, prActivity: {}, merges: {},
  accounts: {}, accountOrder: [], accountsAvailable: null,
  collections: [], collectionsAvailable: null, preferences: { group_by_collection: true },
  beads: {}, beadsActivity: {}, issueDrafts: {}, issueSeed: null, notices: [],
  sideChats: {}, sideChatsLoaded: {}, sideChatActivity: {},
};

export const DEFAULT_CAPABILITIES: Capabilities = {
  keychain: true,
  sandbox: true,
  updates: true,
  hosts: true,
  import: true,
  editor_url_template: null,
  shells: true,
  local_paths: true,
  secrets: "keychain",
};

/**
 * Effective capabilities for `health`; missing fields on older daemons default to enabled.
 * Paths on this computer are offered only on a Local connection, whatever the backend says.
 */
export function effectiveCapabilities(health: Health | null, kind: ConnectionKind = connectionKind()): Capabilities {
  const c = health?.capabilities ?? DEFAULT_CAPABILITIES;
  return {
    keychain: c.keychain ?? true,
    sandbox: c.sandbox ?? true,
    updates: c.updates ?? true,
    hosts: c.hosts ?? true,
    import: c.import ?? true,
    editor_url_template: c.editor_url_template ?? null,
    shells: c.shells ?? true,
    local_paths: (c.local_paths ?? true) && kind === "local" && !health?.hosted,
    secrets: c.secrets ?? (c.keychain === false ? "none" : "keychain"),
    ...(c.secrets_off ? { secrets_off: c.secrets_off } : {}),
    ...(c.pairing ? { pairing: true } : {}),
  };
}

export function useCapabilities(): Capabilities {
  const health = useStore((s) => s.health);
  return useMemo(() => effectiveCapabilities(health), [health]);
}

export function isPaused(): boolean {
  return state.asleep || state.authExpired;
}

/** A worker by id, the review loop's reviewers included. */
export function taskOf(s: Pick<AppState, "tasks" | "reviewers">, id: string): Task | undefined {
  return s.tasks[id] ?? s.reviewers[id];
}

/** The state without a deleted project and its workers, decisions and pull requests. */
function withoutProject(s: AppState, id: unknown): AppState {
  if (typeof id !== "string" || !(id in s.projects)) return s;
  const keep = <T extends { project_id?: string | null }>(r: Record<string, T>) =>
    Object.fromEntries(Object.entries(r).filter(([, v]) => v.project_id !== id));
  const { [id]: _gone, ...projects } = s.projects;
  return { ...s, projects, tasks: keep(s.tasks), reviewers: keep(s.reviewers), decisions: keep(s.decisions), pullRequests: keep(s.pullRequests), artifacts: keep(s.artifacts) };
}

function upsertById<T extends { id: string | number }>(list: T[] | undefined, item: T): T[] {
  const cur = list ?? [];
  const i = cur.findIndex((x) => x.id === item.id);
  return i >= 0 ? cur.map((x, j) => (j === i ? item : x)) : [...cur, item];
}

function upsertBy<T>(list: T[], item: T, key: keyof T): T[] {
  const i = list.findIndex((x) => x[key] === item[key]);
  return i >= 0 ? list.map((x, j) => (j === i ? item : x)) : [...list, item];
}

/** Applies one event. Output bytes are routed separately (see `onOutput`), not kept in state. */
export function applyEvent(s: AppState, e: DaemonEvent): AppState {
  const p = e.payload as any;
  switch (e.type) {
    case "project.updated":
      return { ...s, projects: { ...s.projects, [p.id]: { ...s.projects[p.id], ...p } } };
    case "project.deleted":
      return withoutProject(s, p?.id);
    case "task.created":
      if (p.kind === "review") return { ...s, reviewers: { ...s.reviewers, [p.id]: p } };
      return { ...s, tasks: { ...s.tasks, [p.id]: { ...s.tasks[p.id], ...p } } };
    case "task.state_changed": {
      // quarkd sends `{ task, previous_state }`.
      const t = p?.task as Task | undefined;
      if (typeof t?.id !== "string") return s;
      if (t.kind === "review") return { ...s, reviewers: { ...s.reviewers, [t.id]: t } };
      // A cleared worker leaves every list; the daemon keeps its history.
      if (t.cleared_at) {
        if (!(t.id in s.tasks)) return s;
        const { [t.id]: _gone, ...tasks } = s.tasks;
        return { ...s, tasks };
      }
      // quarkd leaves `parked_at` out once the worker is woken.
      return { ...s, tasks: { ...s.tasks, [t.id]: { ...s.tasks[t.id], parked_at: null, ...t } } };
    }
    case "decision.opened":
    case "decision.answered":
    case "decision.acted":
      return { ...s, decisions: { ...s.decisions, [p.id]: p as Decision } };
    case "rule.updated":
      if (typeof p?.id !== "string") return s;
      return { ...s, rules: { ...s.rules, [p.id]: p as StandingRule } };
    case "memory.proposed":
    case "memory.accepted":
    case "memory.rejected":
    case "memory.filed":
    case "memory.withdrawn":
      if (typeof p?.id !== "string") return s;
      return { ...s, memoryProposals: { ...s.memoryProposals, [p.id]: p as MemoryProposal } };
    case "artifact.published":
    case "artifact.updated": {
      const a = (p as ArtifactChanged | undefined)?.artifact;
      if (typeof a?.id !== "string") return s;
      return { ...s, artifacts: { ...s.artifacts, [a.id]: a } };
    }
    case "artifact.commented":
    case "artifact.comment_updated": {
      const c = p as ArtifactComment | undefined;
      if (typeof c?.id !== "string" || !(c.artifact_id in s.artifactComments)) return s; // loaded on demand
      return { ...s, artifactComments: { ...s.artifactComments, [c.artifact_id]: upsertById(s.artifactComments[c.artifact_id], c) } };
    }
    case "side_chat.updated": {
      const c = p as SideChat | undefined;
      if (typeof c?.id !== "string") return s;
      // A comment thread's or issue draft's chat shows where it lives, not in the Chats list: only say it changed.
      if ([COMMENT_THREAD_ANCHOR, ISSUE_DRAFT_ANCHOR].includes(c.anchor?.kind as string)) return { ...s, sideChatActivity: { ...s.sideChatActivity, [c.id]: (s.sideChatActivity[c.id] ?? 0) + 1 } };
      return {
        ...s,
        sideChats: { ...s.sideChats, [c.id]: c },
        sideChatActivity: { ...s.sideChatActivity, [c.id]: (s.sideChatActivity[c.id] ?? 0) + 1 },
      };
    }
    case "coordinator.message": {
      // Transcript entries are identified by the seq of the event that carried them.
      const cid = p.coordinator_id ?? e.project_id;
      if (!cid || !(cid in s.chat) || !p.entry) return s; // loaded on demand; the fetch includes it
      const item: TranscriptItem = { ...(p.entry as TranscriptEntry), id: e.seq, ...(p.message_id ? { message_id: p.message_id as string } : {}) };
      return { ...s, chat: { ...s.chat, [cid]: upsertById(s.chat[cid], item) } };
    }
    case "coordinator.outbox": {
      const cid = p?.coordinator_id as string | undefined;
      if (!cid || !(cid in s.outbox) || typeof p.id !== "string") return s; // loaded on demand with the chat
      return { ...s, outbox: { ...s.outbox, [cid]: { ...s.outbox[cid], [p.id]: p as OutboxMessage } } };
    }
    case "worker.transcript": {
      const tid = p.task_id as string;
      if (!(tid in s.transcripts) || !p.entry) return s;
      const item: TranscriptItem = { ...(p.entry as TranscriptEntry), id: e.seq };
      return { ...s, transcripts: { ...s.transcripts, [tid]: upsertById(s.transcripts[tid], item) } };
    }
    case "task.event": {
      const tid = p.task_id as string;
      if (!tid) return s;
      return { ...s, taskActivity: { ...s.taskActivity, [tid]: (s.taskActivity[tid] ?? 0) + 1 } };
    }
    case "dispatch.recorded": {
      const tid = p?.task_id as string | undefined;
      if (!tid || !(tid in s.dispatch) || typeof p.id !== "string") return s; // loaded on demand; the fetch includes it
      return { ...s, dispatch: { ...s.dispatch, [tid]: upsertById(s.dispatch[tid], p as DispatchRecord) } };
    }
    case "pr.updated": {
      if (typeof p?.id !== "string") return s;
      return {
        ...s,
        pullRequests: { ...s.pullRequests, [p.id]: { ...s.pullRequests[p.id], ...(p as PullRequest) } },
        prActivity: { ...s.prActivity, [p.id]: (s.prActivity[p.id] ?? 0) + 1 },
      };
    }
    case "pr.removed": {
      const id = p?.pull_request_id as string | undefined;
      if (!id || !(id in s.pullRequests)) return s;
      const { [id]: _gone, ...pullRequests } = s.pullRequests;
      return { ...s, pullRequests };
    }
    case "comment.updated":
    case "check.updated":
    case "review.updated": {
      // Merge the one check or review into a loaded PR; views also refetch it for the rolled-up states.
      const id = p?.pull_request_id as string | undefined;
      if (!id) return s;
      const next = { ...s, prActivity: { ...s.prActivity, [id]: (s.prActivity[id] ?? 0) + 1 } };
      const cur = s.pullRequests[id];
      if (cur && e.type === "check.updated" && p.check?.name) {
        const c = p as CheckUpdated;
        const stale = c.head_sha && cur.head_sha && c.head_sha !== cur.head_sha;
        if (!stale) next.pullRequests = { ...s.pullRequests, [id]: { ...cur, checks: upsertBy(cur.checks, c.check, "name") } };
      } else if (cur && e.type === "review.updated" && p.review?.id) {
        next.pullRequests = { ...s.pullRequests, [id]: { ...cur, reviews: upsertBy(cur.reviews, (p as ReviewUpdated).review, "id") } };
      }
      return next;
    }
    case "account.quota_changed": {
      const q = p as AccountQuotaChanged;
      const cur = q?.account_id ? s.accounts[q.account_id] : undefined;
      if (!cur || !q.quota) return s; // not loaded yet; the next load includes it
      return { ...s, accounts: { ...s.accounts, [cur.id]: { ...cur, quota: q.quota } } };
    }
    case "beads.status":
      if (typeof p?.project_id !== "string") return s;
      return { ...s, beads: { ...s.beads, [p.project_id]: p as BeadsStatus } };
    case "beads.changed": {
      const pid = (p?.project_id ?? e.project_id) as string | undefined;
      if (!pid) return s;
      return { ...s, beadsActivity: { ...s.beadsActivity, [pid]: (s.beadsActivity[pid] ?? 0) + 1 } };
    }
    case "issue_draft.updated":
      if (typeof p?.id !== "string") return s;
      // A reply to the request that changed it may have recorded a newer one already.
      if ((s.issueDrafts[p.id]?.updated_at ?? "") > p.updated_at) return s;
      return { ...s, issueDrafts: { ...s.issueDrafts, [p.id]: p as IssueDraft } };
    case "notice.posted": {
      if (typeof p?.project_id !== "string" || s.notices.some((n) => n.seq === e.seq)) return s;
      const n = { ...(p as Notice), seq: e.seq, ts: e.ts };
      return { ...s, notices: [...s.notices, n].slice(-NOTICES_KEPT) };
    }
    default:
      return s;
  }
}

let state: AppState = initialState;
const listeners = new Set<() => void>();
let notifyScheduled = false;
const raf: (cb: () => void) => void =
  typeof requestAnimationFrame === "function" ? (cb) => requestAnimationFrame(cb) : (cb) => setTimeout(cb, 16);

function commit(next: AppState) {
  if (next === state) return;
  state = next;
  // One React notification per frame: terminal-heavy streams deliver hundreds of events a second.
  if (!notifyScheduled) {
    notifyScheduled = true;
    raf(() => { notifyScheduled = false; listeners.forEach((l) => l()); });
  }
}
function set(patch: Partial<AppState>) { commit({ ...state, ...patch }); }

export function getState() { return state; }
/** Calls `l` (at most once a frame) after the state changes. Returns an unsubscribe. */
export function subscribe(l: () => void): () => void {
  listeners.add(l);
  return () => { listeners.delete(l); };
}
export function useStore<T>(sel: (s: AppState) => T): T {
  return useSyncExternalStore(
    (l) => { listeners.add(l); return () => listeners.delete(l); },
    () => sel(state),
  );
}

// ---- terminal output: a non-React pub/sub so terminals never re-render ----
export type OutputListener = (chunk: TerminalOutput, seq: number) => void;
const outputSubs = new Map<string, Set<OutputListener>>();
const backlog = new Map<string, { chunks: { chunk: TerminalOutput; seq: number }[]; size: number }>();
const BACKLOG_CAP = 2 * 1024 * 1024;

/** Subscribe to a terminal's `worker.output` chunks. `replay` first delivers what arrived before. */
export function onOutput(terminalId: string, fn: OutputListener, replay = true): () => void {
  if (replay) for (const c of backlog.get(terminalId)?.chunks ?? []) fn(c.chunk, c.seq);
  let subs = outputSubs.get(terminalId);
  if (!subs) outputSubs.set(terminalId, (subs = new Set()));
  subs.add(fn);
  return () => subs!.delete(fn);
}
function pushOutput(terminalId: string, chunk: TerminalOutput, seq: number) {
  let b = backlog.get(terminalId);
  if (!b) backlog.set(terminalId, (b = { chunks: [], size: 0 }));
  // A snapshot redraws the whole screen, so nothing before it is worth keeping.
  if (chunk.kind === "snapshot") { b.chunks = []; b.size = 0; }
  b.chunks.push({ chunk, seq });
  b.size += chunk.data_b64.length;
  while (b.size > BACKLOG_CAP && b.chunks.length > 1) b.size -= b.chunks.shift()!.chunk.data_b64.length;
  outputSubs.get(terminalId)?.forEach((fn) => fn(chunk, seq));
}

export function handleEvent(e: DaemonEvent) {
  if (e.seq <= state.lastSeq) return; // duplicate across a reconnect
  if (e.type === "worker.output") {
    const p = e.payload as TerminalOutput;
    if (p.terminal_id) pushOutput(p.terminal_id, p, e.seq);
  }
  const applied = applyEvent(state, e);
  // The cursor always advances; listeners only hear about changes they can see.
  if (applied === state) state = { ...state, lastSeq: e.seq };
  else commit({ ...applied, lastSeq: e.seq });
}

// ---- loading ----
export async function refreshSnapshots() {
  const [projects, decisions, rules, collections, preferences] = await Promise.all([
    api.projects(),
    api.decisions().catch(() => [] as Decision[]),
    api.rules(true).catch(() => [] as StandingRule[]),
    // An older daemon serves no collections; the left list then stays flat.
    api.collections().catch(() => null),
    api.preferences().catch(() => null),
  ]);
  const [lists, proposed, libraries] = await Promise.all([
    Promise.all(projects.map((p) => api.tasks(p.id).catch(() => [] as Task[]))),
    Promise.all(projects.map((p) => api.memoryProposals(p.id).catch(() => [] as MemoryProposal[]))),
    // An older daemon has no library.
    Promise.all(projects.map((p) => api.artifacts(p.id).catch(() => [] as Artifact[]))),
  ]);
  const tasks: Record<string, Task> = {};
  for (const l of lists) for (const t of l) tasks[t.id] = t;
  const memoryProposals: Record<string, MemoryProposal> = {};
  for (const l of proposed) for (const m of l) memoryProposals[m.id] = m;
  const artifacts: Record<string, Artifact> = {};
  for (const l of libraries) for (const a of l) artifacts[a.id] = a;
  set({
    projects: Object.fromEntries(projects.map((p) => [p.id, p])),
    tasks,
    decisions: Object.fromEntries(decisions.map((d) => [d.id, d])),
    rules: Object.fromEntries(rules.map((r) => [r.id, r])),
    memoryProposals,
    artifacts,
    collections: collections ?? [],
    collectionsAvailable: collections !== null,
    ...(preferences ? { preferences } : {}),
    error: null,
  });
  await loadPullRequests().catch(() => undefined);
}

/** Records an artifact the daemon returned, ahead of its event. */
export function putArtifact(a: Artifact) {
  set({ artifacts: { ...state.artifacts, [a.id]: a } });
}

/** Loads a Project's side chats, archived ones too; `side_chat.updated` events keep them current. */
export async function loadSideChats(pid: string): Promise<void> {
  try {
    const [open, archived] = await Promise.all([api.sideChats(pid), api.sideChats(pid, true)]);
    const sideChats = { ...state.sideChats };
    for (const c of [...open, ...archived]) sideChats[c.id] = c;
    set({ sideChats, sideChatsLoaded: { ...state.sideChatsLoaded, [pid]: true } });
  } catch (e) { if (!(e instanceof SigninMovedError)) throw e; }
}

/** Records a side chat the daemon returned, ahead of its event. */
export function putSideChat(c: SideChat) {
  set({ sideChats: { ...state.sideChats, [c.id]: c } });
}

/** Loads an artifact's comments; `artifact.comment*` events keep them current. */
export async function loadArtifactComments(pid: string, artifactId: string): Promise<void> {
  try {
    const list = await api.artifactComments(pid, artifactId);
    set({ artifactComments: { ...state.artifactComments, [artifactId]: list } });
  } catch (e) { if (!(e instanceof SigninMovedError)) throw e; }
}

/** Puts one comment the daemon returned into the store, as its event would. */
export function putArtifactComment(c: ArtifactComment) {
  const list = state.artifactComments[c.artifact_id];
  if (!list) return;
  set({ artifactComments: { ...state.artifactComments, [c.artifact_id]: upsertById(list, c) } });
}

/** Loads a Project's archived artifacts too (the Library's Archived switch), or every Project's
 *  without `pid`; events keep them current. */
export async function loadArchivedArtifacts(pid?: string): Promise<"ok" | "unavailable"> {
  try {
    const list = await (pid ? api.artifacts(pid, { archived: true }) : api.allArtifacts({ archived: true }));
    const artifacts = { ...state.artifacts };
    for (const a of list) artifacts[a.id] = a;
    set({ artifacts });
    return "ok";
  } catch (e) {
    if (e instanceof NotAvailable) return "unavailable";
    throw e;
  }
}

/** Loads one task. A cleared one is not added to the lists, but is returned. */
export async function refreshTask(id: string): Promise<Task> {
  const t = await api.task(id);
  if (t.kind === "review") set({ reviewers: { ...state.reviewers, [t.id]: t } });
  else if (!t.cleared_at) set({ tasks: { ...state.tasks, [t.id]: t } });
  return t;
}

/**
 * Clears a project's done, failed or cancelled workers and says what happened, in a line, with how many
 * were kept for work that has not landed. `discard` throws that work away instead.
 */
export async function clearWorkers(pid: string, state: "done" | "failed" | "cancelled", discard = false): Promise<{ note: string; unlanded: number }> {
  const r = await api.clearTasks(pid, [state], discard);
  const n = r.cleared.length;
  const cleared = n === 0 ? "Nothing cleared." : `Cleared ${n} ${state} ${n === 1 ? "worker" : "workers"}${discard ? ", discarding their work" : ""}.`;
  const unlanded = r.kept.filter((k) => k.code === "unlanded_work" || k.code === "host_unreachable").length;
  if (!r.kept.length) return { note: cleared, unlanded };
  return { note: `${cleared} Kept ${r.kept.map((k) => `${k.title}: ${k.reason}`).join("; ")}.`, unlanded };
}

/**
 * Panels that show a conversation or a transcript register their own load while they are on
 * screen, so `start()` can bring them back after it resets the state (a restore, a switch of
 * connection, a sign-in). The load is the panel's own, so its failures show in the panel, not
 * as the app-wide error. `known` says whether the fresh snapshot still holds the id: a
 * conversation of another connection, or a worker the new snapshot no longer lists, is not asked for.
 */
interface OpenLoad { connection: string; load: () => Promise<unknown>; known?: (s: AppState) => boolean }
const openLoads = new Map<string, OpenLoad>();
export function registerOpenLoad(key: string, load: () => Promise<unknown>, known?: (s: AppState) => boolean): () => void {
  const entry: OpenLoad = { connection: connectionId(), load, known };
  openLoads.set(key, entry);
  return () => { if (openLoads.get(key) === entry) openLoads.delete(key); };
}

/** Whether a load that began under `epoch`/`conn` may still write: a reset since, or another connection, says no. */
function staleLoad(epoch: number, conn: string): boolean {
  return epoch !== resetEpoch || connectionId() !== conn;
}

/** Loads a coordinator's chat; later `coordinator.message` events append to it. */
export async function loadChat(cid: string): Promise<"ok" | "unavailable"> {
  const epoch = resetEpoch, conn = connectionId();
  try {
    const [msgs, outbox] = await Promise.all([
      api.chat(cid),
      // Daemons before the outbox don't serve it; the chat works without it.
      api.outbox(cid).catch(() => [] as OutboxMessage[]),
    ]);
    if (staleLoad(epoch, conn)) return "ok";
    const merged = new Map((state.chat[cid] ?? []).map((m) => [m.id, m]));
    for (const m of msgs) merged.set(m.id, m);
    const sent = { ...state.outbox[cid] };
    for (const m of outbox) sent[m.id] = m;
    set({ chat: { ...state.chat, [cid]: [...merged.values()] }, outbox: { ...state.outbox, [cid]: sent } });
    return "ok";
  } catch (e) {
    if (e instanceof SigninMovedError) return "ok";
    if (e instanceof NotAvailable) return "unavailable";
    throw e;
  }
}

/** Records what the daemon said about a sent message, ahead of its `coordinator.outbox` event. */
export function noteOutbox(m: OutboxMessage) {
  const mine = state.outbox[m.coordinator_id] ?? {};
  const known = mine[m.id];
  if (known && known.updated_at >= m.updated_at) return;
  set({ outbox: { ...state.outbox, [m.coordinator_id]: { ...mine, [m.id]: m } } });
}

/** Loads a worker transcript; later `worker.transcript` events append to it. */
export async function loadTranscript(taskId: string): Promise<"ok" | "unavailable"> {
  const epoch = resetEpoch, conn = connectionId();
  try {
    const entries = await api.transcript(taskId);
    if (staleLoad(epoch, conn)) return "ok";
    const merged = new Map((state.transcripts[taskId] ?? []).map((m) => [m.id, m]));
    for (const m of entries) merged.set(m.id, m);
    set({ transcripts: { ...state.transcripts, [taskId]: [...merged.values()] } });
    return "ok";
  } catch (e) {
    if (e instanceof NotAvailable) return "unavailable";
    throw e;
  }
}

/**
 * Loads a worker's whole transcript from its first entry, a page at a time, for a cleared worker
 * whose transcript is read back rather than followed.
 */
export async function loadFullTranscript(taskId: string): Promise<"ok" | "unavailable"> {
  const epoch = resetEpoch, conn = connectionId();
  try {
    const all: TranscriptItem[] = [];
    for (let after = 0; ;) {
      const page = await api.transcriptPage(taskId, after);
      all.push(...page);
      if (page.length < TRANSCRIPT_PAGE) break;
      const next = Math.max(...page.map((m) => m.id));
      if (next <= after) break;
      after = next;
    }
    if (staleLoad(epoch, conn)) return "ok";
    const merged = new Map((state.transcripts[taskId] ?? []).map((m) => [m.id, m]));
    for (const m of all) merged.set(m.id, m);
    set({ transcripts: { ...state.transcripts, [taskId]: [...merged.values()] } });
    return "ok";
  } catch (e) {
    if (e instanceof NotAvailable) return "unavailable";
    throw e;
  }
}

/** Loads a task's dispatch records; later `dispatch.recorded` events append to them. */
export async function loadDispatch(taskId: string): Promise<"ok" | "unavailable"> {
  try {
    const records = await api.dispatch(taskId);
    const merged = new Map((state.dispatch[taskId] ?? []).map((r) => [r.id, r]));
    for (const r of records) merged.set(r.id, r);
    const sorted = [...merged.values()].sort((a, b) => a.recorded_at.localeCompare(b.recorded_at));
    set({ dispatch: { ...state.dispatch, [taskId]: sorted } });
    return "ok";
  } catch (e) {
    if (e instanceof SigninMovedError) return "ok";
    if (e instanceof NotAvailable) return "unavailable";
    throw e;
  }
}

/** Records a decision the daemon returned, e.g. from answering it; the event may arrive before or after. */
export function upsertDecision(d: Decision) {
  set({ decisions: { ...state.decisions, [d.id]: d } });
}

/** Records a rule the daemon returned, e.g. from revoking it. */
export function upsertRule(r: StandingRule) {
  set({ rules: { ...state.rules, [r.id]: r } });
}

/** Records a memory proposal the daemon returned from accepting or rejecting it. */
export function upsertMemoryProposal(m: MemoryProposal) {
  set({ memoryProposals: { ...state.memoryProposals, [m.id]: m } });
}

/** Loads every PR across Projects. Answers "unavailable" while the daemon has no PR center. */
export async function loadPullRequests(): Promise<"ok" | "unavailable"> {
  try {
    const prs = await api.pullRequests();
    set({ pullRequests: Object.fromEntries(prs.map((x) => [x.id, x])), prsAvailable: true });
    return "ok";
  } catch (e) {
    if (e instanceof SigninMovedError) return "ok";
    if (e instanceof NotAvailable) { set({ prsAvailable: false }); return "unavailable"; }
    throw e;
  }
}

export async function refreshPullRequest(id: string) {
  const pr = await api.pullRequest(id);
  set({ pullRequests: { ...state.pullRequests, [pr.id]: pr } });
  return pr;
}

/** A merge from the app: running until `note` says how it ended. */
export interface MergeAttempt { busy: boolean; note: { ok: boolean; text: string } | null }

/** Merges `id` through the daemon and keeps the outcome in the store, so leaving the PR view loses neither. */
export async function mergePullRequest(id: string) {
  const askedSignin = currentSignin();
  const mark = (m: MergeAttempt) => { if (!signinMovedSince(askedSignin)) set({ merges: { ...state.merges, [id]: m } }); };
  mark({ busy: true, note: null });
  try {
    const merged = await api.mergePullRequest(id);
    if (merged && typeof merged === "object") setPullRequest(merged);
    else await refreshPullRequest(id).catch(() => undefined);
    mark({ busy: false, note: { ok: true, text: "Merged" } });
  } catch (e) {
    if (e instanceof SigninMovedError) return;
    const text = e instanceof NotAvailable ? "Merging is not available from this daemon yet"
      : `Not merged: ${(e instanceof Error ? e.message : String(e)).replace(/^merge refused: /, "")}`;
    mark({ busy: false, note: { ok: false, text } });
  }
}

export async function closePullRequest(id: string) {
  const askedSignin = currentSignin();
  const mark = (m: MergeAttempt) => { if (!signinMovedSince(askedSignin)) set({ merges: { ...state.merges, [id]: m } }); };
  mark({ busy: true, note: null });
  try {
    const closed = await api.closePullRequest(id);
    if (closed && typeof closed === "object") setPullRequest(closed);
    else await refreshPullRequest(id).catch(() => undefined);
    mark({ busy: false, note: { ok: true, text: "Closed without merging" } });
  } catch (e) {
    if (e instanceof SigninMovedError) return;
    const text = e instanceof NotAvailable ? "Closing is not available from this daemon yet"
      : `Not closed: ${e instanceof Error ? e.message : String(e)}`;
    mark({ busy: false, note: { ok: false, text } });
  }
}

/** Takes a PR out of Quark, leaving the forge alone. True once it is gone; otherwise the reason is noted on the PR. */
export async function removePullRequest(id: string): Promise<boolean> {
  const mark = (m: MergeAttempt) => set({ merges: { ...state.merges, [id]: m } });
  mark({ busy: true, note: null });
  try {
    await api.removePullRequest(id);
    const { [id]: _gone, ...pullRequests } = state.pullRequests;
    set({ pullRequests });
    mark({ busy: false, note: null });
    return true;
  } catch (e) {
    const text = e instanceof NotAvailable ? "Removing is not available from this daemon yet"
      : `Not removed: ${e instanceof Error ? e.message : String(e)}`;
    mark({ busy: false, note: { ok: false, text } });
    return false;
  }
}

export function setPullRequest(pr: PullRequest) {
  set({ pullRequests: { ...state.pullRequests, [pr.id]: pr } });
}

/** Loads every account. Answers "unavailable" while the daemon has no accounts. */
export async function loadAccounts(refresh = false): Promise<"ok" | "unavailable"> {
  try {
    setAccounts(await api.accounts(refresh));
    return "ok";
  } catch (e) {
    if (e instanceof SigninMovedError) return "ok";
    if (e instanceof NotAvailable) { set({ accountsAvailable: false }); return "unavailable"; }
    throw e;
  }
}

export function setAccounts(list: Account[]) {
  set({ accounts: Object.fromEntries(list.map((a) => [a.id, a])), accountOrder: list.map((a) => a.id), accountsAvailable: true });
}

/** Loads a Project's Beads status; `beads.status` events keep it current. */
export async function loadBeads(pid: string): Promise<"ok" | "unavailable"> {
  try {
    const before = state.beads[pid];
    const b = await api.beads(pid);
    // A `beads.status` event that arrived while this was in flight is newer than the answer:
    // a project's Beads set up while the page loaded would otherwise stay "setting up".
    if (state.beads[pid] === before) setBeads(b);
    return "ok";
  } catch (e) {
    if (e instanceof SigninMovedError) return "ok";
    if (e instanceof NotAvailable) return "unavailable";
    throw e;
  }
}

/** Records a Beads status the daemon returned, e.g. from setting it up or syncing. */
export function setBeads(b: BeadsStatus) {
  set({ beads: { ...state.beads, [b.project_id]: b } });
}

/** Loads a Project's New issue side chats; `issue_draft.updated` events keep them current. */
export async function loadIssueDrafts(pid: string) {
  try {
    const list = await api.issueDrafts(pid);
    set({ issueDrafts: { ...state.issueDrafts, ...Object.fromEntries(list.map((d) => [d.id, d])) } });
  } catch (e) { if (!(e instanceof SigninMovedError)) throw e; }
}

/** Records a draft the daemon returned; the event may arrive before or after, so the newer one wins. */
export function upsertIssueDraft(d: IssueDraft) {
  const cur = state.issueDrafts[d.id];
  if (cur && cur.updated_at > d.updated_at) return;
  set({ issueDrafts: { ...state.issueDrafts, [d.id]: d } });
}

export function setIssueSeed(seed: AppState["issueSeed"]) {
  set({ issueSeed: seed });
}

/** Replaces the app-wide preferences the daemon answered with. */
export function setPreferences(p: Preferences) {
  set({ preferences: p });
}

/** Replaces the collections, after creating, renaming, reordering or removing one. */
export function setCollections(list: Collection[]) {
  set({ collections: list, collectionsAvailable: true });
}

export function addProject(p: Project) {
  set({ projects: { ...state.projects, [p.id]: p } });
}

/** Forgets a deleted project, as its `project.deleted` event would. */
export function removeProject(id: string) {
  const next = withoutProject(state, id);
  if (next !== state) commit(next);
}

// ---- event stream ----
// A stream can die without a close event reaching the page (a network change, sleep, or a proxy
// that drops its side), while ordinary requests keep working on other connections. So nothing
// here waits for the network without a limit, and a watch compares the daemon's last event with
// ours: a daemon that is ahead of a stream that brings nothing means the stream is dead.

/** How often the open stream is checked against the daemon. */
export const STREAM_CHECK_MS = 20_000;
/** How long events the daemon already has may take to arrive before the stream counts as dead. */
export const STREAM_GRACE_MS = 5_000;
/** The longest wait for a health answer, or for the stream to open. */
export const STREAM_WAIT_MS = 15_000;

let ws: WebSocket | null = null;
let watchTimer: ReturnType<typeof setInterval> | null = null;
/** The stream being checked: one check of it at a time. */
let checking: WebSocket | null = null;
/** Checks in a row the daemon did not answer. */
let missedChecks = 0;
let backoff = 250;
let generation = 0;
/** Raised only when start() resets the state. A load in flight across a sleep and wake (which
 *  raise `generation` but reset nothing) is still right, so staleness must compare this, not `generation`. */
let resetEpoch = 0;
let reconnectTimer: ReturnType<typeof setTimeout> | null = null;

function clearReconnectTimer() {
  if (reconnectTimer !== null) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
}

/** `p`, or a rejection once `ms` pass without an answer. */
function within<T>(p: Promise<T>, ms: number, what: string): Promise<T> {
  return new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(`${what} took too long`)), ms);
    p.then(resolve, reject).finally(() => clearTimeout(t));
  });
}

/** Leaves the current stream, which may never report its own close, and reconnects from the last event. */
function dropStream(why: string) {
  const sock = ws;
  ws = null;
  missedChecks = 0;
  console.warn(`event stream dropped: ${why}; reconnecting from event ${state.lastSeq}`);
  sock?.close();
  set({ connected: false });
  void probeAndReconnect(generation);
}

/** Reconnects when the open stream has stopped bringing events the daemon has, and starts over when the daemon went back. */
export async function checkStream(opts: { sessionCheck?: boolean } = {}): Promise<void> {
  // The interval tick is not an occasion: the sign-in check runs on focus,
  // visibility and online, and before a reconnect, never while idle.
  const gen = generation;
  if (opts.sessionCheck !== false) await checkWebSession({ event: true });
  // A fresh start begun by the check above is a new generation: this tick
  // belongs to the old one and must not go on with it.
  if (gen !== generation) return;
  const sock = ws;
  const current = () => ws === sock && gen === generation && state.connected && !state.asleep && !state.authExpired;
  if (!sock || checking === sock || !current()) return;
  checking = sock;
  try {
    const before = state.lastSeq;
    let head: number;
    try {
      head = (await within(api.health(), STREAM_WAIT_MS, "The health check")).last_seq;
    } catch {
      if (current() && state.saving) { dropStream("a snapshot is being saved"); return; }
      // One slow answer proves nothing; two in a row and the stream is no better off.
      if (current() && state.lastSeq === before && ++missedChecks >= 2) dropStream("the daemon did not answer twice");
      return;
    }
    missedChecks = 0;
    if (head < before && current()) { void start({ sameSignin: true }); return; }
    if (state.saving) set({ saving: false }); // over, and the stream came through it
    if (head <= before) return;
    await new Promise((r) => setTimeout(r, STREAM_GRACE_MS));
    if (current() && state.lastSeq === before) dropStream(`the daemon is at event ${head}`);
  } finally {
    if (checking === sock) checking = null;
  }
}

function watchStream() {
  const first = watchTimer === null;
  if (watchTimer !== null) clearInterval(watchTimer);
  watchTimer = setInterval(() => void checkStream({ sessionCheck: false }), STREAM_CHECK_MS);
  if (!first) return;
  if (typeof window === "undefined" || typeof document === "undefined") return;
  // Back from sleep, another network or another window: find out now, not at the next tick.
  // checkStream asks the hosted page's sign-in first, so a changed one reloads instead.
  const now = () => { if (document.visibilityState !== "hidden") void checkStream(); };
  window.addEventListener("online", now);
  window.addEventListener("focus", now);
  document.addEventListener("visibilitychange", now);
}

function applyHealthMetadata(health: Health) {
  set({ health, instanceId: health.instance_id ?? state.instanceId });
  const mismatch = apiMismatch(health.api_version, health.api_min, health.version);
  if (mismatch) set({ error: mismatch });
}

function instanceChanged(health: Health): boolean {
  const prevInstanceId = state.instanceId ?? state.health?.instance_id ?? null;
  return Boolean(prevInstanceId && health.instance_id && health.instance_id !== prevInstanceId);
}

/**
 * Whether the daemon is behind the last event this app saw. A Cluster restored from a snapshot counts its
 * events again from there, so what it sends would pass for duplicates until it caught up.
 */
function wentBack(health: Health): boolean {
  return health.last_seq < state.lastSeq;
}

/** Pause event stream and polling when auth fails (401). */
export function markAuthExpired(code: string | null = null) {
  generation++;
  clearReconnectTimer();
  const sock = ws;
  ws = null;
  sock?.close();
  // The sign-in ended once: further 401s while already signed out must not
  // raise the epoch again, or keyed pages would remount (and re-ask) forever.
  set({ authExpired: true, authEpoch: state.authExpired ? state.authEpoch : state.authEpoch + 1, codeNeeded: needsCode(code), connected: false });
}

/** Pause event stream and polling when the workspace goes to sleep (503 + ASLEEP_HEADER). */
export function markAsleep() {
  generation++;
  clearReconnectTimer();
  const sock = ws;
  ws = null;
  sock?.close();
  set({ asleep: true, saving: false, connected: false });
}

setAuthExpiredHandler(markAuthExpired);
setWorkspaceAsleepHandler(markAsleep);
// A first sign-in id arriving after data loaded without one starts the page
// afresh, as after a new sign-in in this window.
setUnknownWebSessionHandler(() => { void start(); });

// Module-level caches that hold loaded data outside the store register a clearer here.
// `start()` runs them when a new sign-in begins, before it asks the daemon anything, so
// each sign-in starts from empty caches. A same-sign-in start does not run them.
const signinClearers = new Set<() => void>();
export function onNewSignin(fn: () => void): () => void {
  signinClearers.add(fn);
  return () => { signinClearers.delete(fn); };
}
function runSigninClearers() { signinClearers.forEach((fn) => { try { fn(); } catch { /* a cache must not block a sign-in */ } }); }
/** The current sign-in's counter, so a request can tell whether its answer is still for this sign-in. */
export function signinEpochNow(): number { return state.signinEpoch; }
setSavingHandler(() => { if (!state.saving) set({ saving: true }); });

function scheduleHealthProbe(gen: number, delay: number) {
  clearReconnectTimer();
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    if (gen !== generation || state.asleep || state.authExpired) return;
    if (!state.health) { void start({ sameSignin: true }); return; }
    void probeAndReconnect(gen);
  }, delay);
}

async function probeAndReconnect(gen: number) {
  // A hosted page whose cookie changed sign-in reloads here, before asking again.
  await checkWebSession();
  if (gen !== generation) return;
  const delay = state.saving ? Math.min(backoff, 1000) : backoff; // back in seconds: don't make people wait longer
  backoff = Math.min(backoff * 2, 5000);
  try {
    const health = await within(api.health(), STREAM_WAIT_MS, "The health check");
    if (gen !== generation || state.asleep || state.authExpired) return;
    if (instanceChanged(health) || wentBack(health)) {
      void start({ sameSignin: true });
      return;
    }
    if (!state.health) {
      void start({ sameSignin: true });
      return;
    }
    applyHealthMetadata(health);
    clearReconnectTimer();
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      if (gen !== generation || state.asleep || state.authExpired) return;
      connect(state.lastSeq);
      refreshSnapshots().catch((err) => {
        if (gen === generation && !state.asleep && !state.authExpired) {
          set({ error: String(err.message ?? err) });
        }
      });
    }, delay);
  } catch {
    if (gen !== generation || state.asleep || state.authExpired) return;
    scheduleHealthProbe(gen, delay);
  }
}

async function connect(cursor: number | null) {
  const gen = generation;
  // This check before the event stream must stay: after a new sign-in it is a new ask, also when the one in start() shared an ask from before it.
  await checkWebSession();
  if (gen !== generation) return;
  within(socketTo("/v1/events" + (cursor === null ? "" : `?cursor=${cursor}`)), STREAM_WAIT_MS, "Signing in to the event stream")
    .then((to) => {
      if (gen !== generation) return;
      try { openSocket(to, gen); }
      catch (err) { // e.g. a verify-quark page's guard refusing the socket outright
        set({ connected: false, error: String((err as Error)?.message ?? err) });
        setTimeout(() => { if (gen === generation) connect(cursor); }, backoff);
        backoff = Math.min(backoff * 2, 5000);
      }
    })
    .catch((err) => {
      if (gen !== generation) return;
      set({ connected: false, error: String(err?.message ?? err) });
      setTimeout(() => { if (gen === generation) connect(cursor); }, backoff);
      backoff = Math.min(backoff * 2, 5000);
    });
}

function openSocket(to: { url: string; protocols?: string[] }, gen: number) {
  const sock = new WebSocket(to.url, to.protocols);
  ws = sock;
  const opening = setTimeout(() => {
    if (ws === sock && gen === generation) dropStream("it did not open");
  }, STREAM_WAIT_MS);
  sock.onopen = () => { clearTimeout(opening); backoff = 250; set({ connected: true, saving: false, error: null }); };
  sock.onmessage = (m) => {
    if (ws !== sock) return; // a stream already left
    let e: DaemonEvent;
    try { e = JSON.parse(m.data); } catch { return; }
    handleEvent(e);
  };
  sock.onclose = () => {
    clearTimeout(opening);
    if (ws !== sock || gen !== generation) return;
    ws = null;
    set({ connected: false });
    if (state.asleep || state.authExpired) return;
    // Probe /v1/health before scheduling a WebSocket reconnect so 503-asleep pauses immediately.
    void probeAndReconnect(gen);
  };
  sock.onerror = () => {
    if (ws !== sock || gen !== generation || state.asleep || state.authExpired) return;
    set({ error: "Lost the connection to the daemon" });
  };
}

/** How long Resume keeps asking while the workspace wakes (a cold boot from a snapshot can take a minute). */
const WAKE_FOR_MS = 180_000;
const WAKE_EVERY_MS = 2_000;

/** `/v1/health` with `X-Quark-Wake: 1`, asked again while the gateway answers 503 because it is still waking. */
async function wakeHealth(gen: number) {
  const until = Date.now() + WAKE_FOR_MS;
  for (;;) {
    try {
      return await api.health({ wake: true });
    } catch (e) {
      const waking = e instanceof ApiError && e.status === 503 && !(e instanceof WorkspaceAsleepError);
      if (!waking || gen !== generation || Date.now() >= until) throw e;
      await new Promise((r) => setTimeout(r, WAKE_EVERY_MS));
    }
  }
}

/** Wake a sleeping workspace (`X-Quark-Wake: 1`) and resume from `lastSeq` (or restart if needed). */
export async function resumeWorkspace(): Promise<void> {
  generation++;
  const gen = generation;
  clearReconnectTimer();
  backoff = 250;
  const hadHealth = !!state.health;
  const prevInstanceId = state.instanceId ?? state.health?.instance_id ?? null;
  await checkWebSession();
  if (gen !== generation) return;
  const health = await wakeHealth(gen);
  if (gen !== generation) return;
  if (!hadHealth || wentBack(health) || (prevInstanceId && health.instance_id && health.instance_id !== prevInstanceId)) {
    await start({ sameSignin: true });
    return;
  }
  set({ asleep: false, error: null });
  applyHealthMetadata(health);
  connect(state.lastSeq);
  refreshSnapshots().catch((err) => {
    if (gen === generation && !state.asleep && !state.authExpired) {
      set({ error: String(err.message ?? err) });
    }
  });
}

/** (Re)connects to the current daemon: snapshot cursor first, then REST snapshots, then events. */
export async function start(opts: { sameSignin?: boolean } = {}) {
  // A sign-in that had ended is always a new one, whatever the caller says.
  const isNewSignin = !opts.sameSignin || state.authExpired;
  if (isNewSignin) {
    // Before the clearers: requests made under the previous sign-in stop here.
    beginSignin();
    state = { ...state, signinEpoch: state.signinEpoch + 1 };
    runSigninClearers();
  }
  generation++;
  const gen = generation;
  const conn = connectionId();
  clearReconnectTimer();
  backoff = 250;
  missedChecks = 0;
  watchStream();
  const prev = ws;
  ws = null;
  prev?.close();
  resetEpoch++;
  state = { ...initialState, authEpoch: state.authEpoch + 1, signinEpoch: state.signinEpoch };
  set({});
  backlog.clear();
  let cursor: number | null = null;
  // A hosted page whose cookie changed sign-in reloads here, before asking again.
  await checkWebSession();
  if (gen !== generation) return;
  try {
    const health = await api.health();
    if (gen !== generation) return;
    applyHealthMetadata(health);
    cursor = health.last_seq;
  } catch (e) {
    if (gen !== generation) return;
    if (e instanceof WorkspaceAsleepError || state.asleep || state.authExpired) return;
    if (!state.saving) set({ error: `Cannot reach the daemon: ${String((e as Error).message ?? e)}` });
  }
  if (gen !== generation || state.asleep || state.authExpired) return;
  state = { ...state, lastSeq: cursor ?? 0 };
  try { await refreshSnapshots(); } catch (e) {
    if (gen !== generation || state.asleep || state.authExpired) return;
    set({ error: String((e as Error).message ?? e) });
  }
  if (gen !== generation || state.asleep || state.authExpired) return;
  // Bring back the conversations and transcripts on screen, for this connection only and
  // only ids the fresh snapshot still knows. Each load is the panel's own, with a time
  // limit, so one that hangs or fails does not keep the stream from connecting, and a
  // late answer is dropped by the load itself. The registry, not the reset state, is the
  // record, so a second start() before this one finished still finds them.
  const toRun = [...openLoads.values()].filter((e) => e.connection === conn && (!e.known || e.known(state)));
  await Promise.allSettled(toRun.map((e) => within(e.load(), STREAM_WAIT_MS, "Reloading an open panel")));
  if (gen !== generation || state.asleep || state.authExpired) return;
  connect(cursor);
}
