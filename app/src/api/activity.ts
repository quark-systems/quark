// A Project's activity: one timeline of its whole run (what people said, what the coordinator
// thought and did, workers, pull requests, decisions, memories, issues, artifacts), newest first.

import { enc, req } from "./client";

export type ActivityKind =
  | "message" | "reply" | "thinking" | "orchestration"
  | "task_started" | "task_report" | "task_done" | "task_failed" | "task_blocked" | "task_cancelled"
  | "decision_opened" | "decision_answered"
  | "pr_opened" | "pr_updated" | "pr_merged" | "pr_closed" | "checks_failed" | "checks_passed" | "checks_cancelled"
  | "memory_proposed" | "memory_decided" | "issue_created" | "issue_closed"
  | "artifact_published" | "artifact_updated" | "notice";
export type ActorKind = "person" | "coordinator" | "worker" | "quark";
export type ActivityStatus = "info" | "running" | "ok" | "failed" | "needs_you";
export type ActivityRefKind = "task" | "pull_request" | "decision" | "memory" | "issue" | "artifact";

export interface ActivityActor { kind: ActorKind; name?: string | null; task_id?: string | null }
export interface ActivityRef { kind: ActivityRefKind; id: string; label: string; url?: string | null }
export interface ActivityEntry {
  /** Unique and in time order. */
  seq: number; at: string; project_id: string; kind: ActivityKind; actor: ActivityActor;
  /** One sentence. */
  text: string;
  /** Longer Markdown: a reply, the coordinator's reasoning, a report. */
  detail?: string | null;
  /** How it read when logged; a `needs_you` entry's decision or memory says whether it still does. */
  status: ActivityStatus;
  refs?: ActivityRef[];
}
/** Newest first. `head` goes back as `after` to catch up; `more` means older entries exist. */
export interface ActivityPage { entries: ActivityEntry[]; head: number; more: boolean }
export interface ActivityQuery { before?: number; after?: number; limit?: number }

function query(q: ActivityQuery): string {
  const p = Object.entries(q).filter(([, v]) => v != null).map(([k, v]) => `${k}=${v}`);
  return p.length ? `?${p.join("&")}` : "";
}

export const activityApi = {
  projectActivity: (projectId: string, q: ActivityQuery = {}) =>
    req<ActivityPage>("GET", `/v1/projects/${enc(projectId)}/activity${query(q)}`),
  allActivity: (q: ActivityQuery = {}) => req<ActivityPage>("GET", `/v1/activity${query(q)}`),
};
