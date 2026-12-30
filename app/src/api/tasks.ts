// Tasks: state, steering, failovers and the changes a worker made.

import type { Issue } from "./beads";
import type { Accountable, StartedBy } from "./attribution";
import { enc, req } from "./client";

export type TaskState =
  | "queued" | "running" | "needs_decision" | "blocked" | "paused"
  | "in_review" | "done" | "failed" | "cancelled" | "unknown";
export type TaskKind = "ship" | "scout" | "review";
/** How the current worker, or the last one when it has ended, was started with respect to its own process list. `reason` is only sent for `fallback`. */
export interface ProcessOnly {
  state: "wrapped" | "off" | "fallback" | "unknown" | (string & {});
  reason?: string | null;
}
export interface Task {
  id: string; project_id: string; title: string; state: TaskState;
  kind?: TaskKind | null; state_note?: string | null; harness?: string | null;
  pull_request_url?: string | null; created_at: string; updated_at: string;
  /** The account the worker was started under (an `Account.id`), when its harness has accounts. */
  account_id?: string | null;
  /** Rate limits the worker hit, oldest first, and where it moved (quark#26). */
  failovers?: AccountFailover[];
  /** The model the worker runs: what its session log reports, else what it was started with. */
  model?: string | null;
  /** The git branch checked out in the task's working copy, while it exists. */
  branch?: string | null;
  /** When the finished worker was cleared off the board; its history is kept. */
  cleared_at?: string | null;
  /** When the waiting worker was parked: stopped, its working copy kept, woken when needed. */
  parked_at?: string | null;
  /** Non-fatal launch warnings for the current worker, such as a harness that may stop to ask before work outside its worktree, a prepare being retried, or OpenCode without Quark's tools. */
  warnings?: { reason: string; kind?: "launch" | "retry" | "opencode_config" | null }[];
  /** How the current worker, or the last one when it has ended, was started with respect to its own process list; absent on an older Quark that does not send it. */
  process_only?: ProcessOnly | null;
  /** What started this task, as a snapshot from its first start; absent when not known. */
  started_by?: StartedBy | null;
  /** Who is accountable for this task, as a snapshot from its first start; absent when not known. */
  accountable?: Accountable | null;
}

/** What clearing a project's finished workers did (`POST /v1/projects/{id}/tasks:clear`). */
export interface ClearedTasks {
  cleared: string[];
  /** Workers left on the board: `unlanded_work` (their worktree holds work), `host_unreachable` (their worker host did not wake to check) or `engine_failed`. */
  kept: { task_id: string; title: string; code: string; reason: string }[];
}

export type FailoverOutcome = "relaunched" | "no_healthy_account" | "relaunch_failed";
export interface AccountFailover {
  from_account_id: string; to_account_id?: string | null; pool?: string | null;
  outcome: FailoverOutcome; signal: string; detail?: string | null; at: string;
}
export type ChangeStatus = "added" | "modified" | "deleted" | "renamed" | "copied" | "type_changed" | "untracked";
export interface ChangedFile {
  path: string; old_path?: string | null; status: ChangeStatus; additions?: number | null; deletions?: number | null;
}
export interface TaskChanges { task_id: string; base_ref: string; base: string; head: string; files: ChangedFile[] }
export interface TaskDiff { task_id: string; base: string; path?: string | null; patch: string; truncated: boolean }

/** How a task's changes reach a pull request. */
export type TaskDelivery = "gated" | "direct" | "local_only";
/** A task's brief as the coordinator wrote it. */
export interface DispatchBrief {
  /** The whole brief, Markdown. */
  markdown: string;
  /** The section restating what you asked for, without its heading. */
  intent?: string | null;
  /** The section where the coordinator specifies the work, without its heading. */
  spec?: string | null;
  /** The brief as the worker was started with it, when the engine wraps the coordinator's. */
  launch?: string | null;
}
/** How and why a task's worker was dispatched (`GET /v1/tasks/{id}/brief`); unknown parts are null. */
export interface TaskBrief {
  task_id: string;
  /** The issue it was dispatched for: the first issue id in its title, then its brief. */
  issue?: Issue | null;
  brief?: DispatchBrief | null;
  dispatched_at?: string | null;
  dispatched_by?: string | null;
  delivery?: TaskDelivery | null;
  merges_without_asking?: boolean | null;
  pull_request_url?: string | null;
}

/** `delivered`: typed into its session, and it has not reacted since. */
export type TaskMessageStatus = "queued" | "delivered" | "read" | "answered";
export interface TaskMessage {
  id: string; text: string; status: TaskMessageStatus;
  sent_at?: string | null; delivered_at?: string | null; read_at?: string | null; answered_at?: string | null;
}

/** One kind of token; `usd` is absent when the price is unknown or the harness gives one figure for the whole call. */
export interface CostPart { tokens: number; usd?: number | null }
export interface ModelCost {
  model: string; calls: number;
  /** Input neither read from the prompt cache nor written to it. */
  fresh: CostPart;
  cache_write: CostPart; cache_read: CostPart; output: CostPart;
  usd?: number | null;
}
/** One turn: from a prompt (the brief, a message, a wake) to the next. */
export interface CostStep {
  id: string; at: string; trigger: "brief" | "message" | "other";
  /** The message that started it. */
  text?: string | null;
  models: ModelCost[];
}
export interface TaskCost { steps: CostStep[] }

export const tasksApi = {
  tasks: (pid: string) => req<Task[]>("GET", `/v1/projects/${enc(pid)}/tasks`),
  task: (id: string) => req<Task>("GET", `/v1/tasks/${enc(id)}`),
  /** With `interrupt`, stops the worker's turn first, so it reads the message now instead of at its next step. */
  steer: (id: string, text: string, interrupt = false) =>
    req<void>("POST", `/v1/tasks/${enc(id)}/messages`, interrupt ? { text, interrupt } : { text }),
  /** The messages sent to the task's workers, oldest first. */
  taskMessages: (id: string) => req<TaskMessage[]>("GET", `/v1/tasks/${enc(id)}/messages`),
  /** Takes back a message still `queued`; 400 once the worker has it. */
  withdrawMessage: (id: string, message: string) => req<void>("DELETE", `/v1/tasks/${enc(id)}/messages/${enc(message)}`),
  /** What its workers cost, turn by turn. */
  taskCost: (id: string) => req<TaskCost>("GET", `/v1/tasks/${enc(id)}/cost`),
  /** Presses the worker's interrupt key; it keeps running and reads the next message. */
  interruptTask: (id: string) => req<void>("POST", `/v1/tasks/${enc(id)}:interrupt`),
  /** Starts a parked worker again, resuming its conversation, to wait for a message. */
  wakeTask: (id: string) => req<void>("POST", `/v1/tasks/${enc(id)}:wake`),
  cancel: (id: string) => req<void>("POST", `/v1/tasks/${enc(id)}:cancel`),
  relaunch: (id: string) => req<void>("POST", `/v1/tasks/${enc(id)}:relaunch`),
  /** With `discard`, work that has not landed is thrown away; commits stay on the worker's branch. */
  clearTask: (id: string, discard = false) =>
    req<void>("POST", `/v1/tasks/${enc(id)}:clear`, discard ? { discard } : undefined),
  clearTasks: (pid: string, states: TaskState[] = ["done", "failed", "cancelled"], discard = false) =>
    req<ClearedTasks>("POST", `/v1/projects/${enc(pid)}/tasks:clear`, { states, discard }),
  brief: (id: string) => req<TaskBrief>("GET", `/v1/tasks/${enc(id)}/brief`),
  changes: (id: string) => req<TaskChanges>("GET", `/v1/tasks/${enc(id)}/changes`),
  diff: (id: string, path?: string) =>
    req<TaskDiff>("GET", `/v1/tasks/${enc(id)}/diff` + (path ? `?path=${enc(path)}` : "")),
};
