// The inbox's contents, kept pure so they are easy to test: everything waiting on you, everything
// running, and what just failed or finished, folded from what the app already holds.
import type { Decision, MemoryProposal, PullRequest, Task } from "./api";
import type { Route } from "./nav";
import { askedBy } from "./decisions";
import { coordinatorScreenPrompt, promptTitle, screenPrompt } from "./screenPrompt";

export type InboxLane = "needs" | "running" | "failed" | "done";
export type InboxKind = "decision" | "prompt" | "memory" | "worker" | "pr";
export type InboxFilter = "all" | "decision" | "prompt" | "memory" | "failed";

export interface InboxItem {
  key: string; lane: InboxLane; kind: InboxKind;
  /** The word on the card: Decision, Prompt, Memory, Stuck, Running, Check failed, Merged. */
  word: string;
  projectId: string; at: string; title: string;
  /** Who is on it, or why it waits. */
  detail: string | null;
  route: Route;
  /** The worker it is about, whose last steps the card can show. */
  taskId?: string;
  decision?: Decision; memory?: MemoryProposal; task?: Task;
}

/** How long finished work stays in the inbox. */
export const DONE_FOR = 24 * 3_600_000;

export interface InboxSource {
  decisions: Record<string, Decision>; memories: Record<string, MemoryProposal>;
  prs: Record<string, PullRequest>; tasks: Record<string, Task>;
}

const LANES: InboxLane[] = ["needs", "running", "failed", "done"];
const join = (...parts: (string | null | undefined)[]) => parts.filter(Boolean).join(" · ") || null;

/** Every item, each lane in its own order: what waits on you and what runs oldest first, the rest newest first. */
export function inboxItems({ decisions, memories, prs, tasks }: InboxSource, now: number, hidden: ReadonlySet<string> = new Set()): InboxItem[] {
  const out: InboxItem[] = [];
  const asked = new Set<string>();
  for (const d of Object.values(decisions)) {
    if (d.state !== "open") continue;
    if (d.task_id) asked.add(d.task_id);
    const p = screenPrompt(d.question) ?? coordinatorScreenPrompt(d);
    out.push({
      key: "decision:" + d.id, lane: "needs", kind: p ? "prompt" : "decision", word: p ? "Prompt" : "Decision",
      projectId: d.project_id, at: d.opened_at, title: p ? promptTitle(p) : d.question,
      detail: p ? join(d.task_id ? tasks[d.task_id]?.title ?? "A worker" : "The coordinator", "read off its screen")
        : d.brief?.recommended ? `Recommended: ${d.brief.recommended}` : `Asked by ${askedBy(d, tasks)}`,
      route: { name: "decisions", project: d.project_id, id: d.id }, taskId: d.task_id ?? undefined, decision: d,
    });
  }
  for (const m of Object.values(memories)) {
    // Learnings the coordinator has not vetted yet (triage) may still be dropped, so they do not ask for you.
    if (m.state !== "proposed") continue;
    const verb = m.change === "forget" ? "Forget" : m.change === "revise" ? "Revise to" : "Remember";
    out.push({
      key: "memory:" + m.id, lane: "needs", kind: "memory", word: "Memory", projectId: m.project_id, at: m.proposed_at,
      title: `${verb}: ${m.text}`, detail: m.reason ?? `Proposed by ${m.source === "worker" ? "a worker" : "the coordinator"}`,
      route: { name: "memory", project: m.project_id, id: m.id }, memory: m,
    });
  }
  const merged = new Set<string>();
  for (const p of Object.values(prs)) {
    const title = `#${p.number} ${p.title ?? p.repo}`;
    const route: Route = { name: "pulls", project: p.project_id, id: p.id };
    const by = p.task_id ? tasks[p.task_id]?.title : null;
    if ((p.state === "open" || p.state === "draft") && p.checks_state === "failing") {
      out.push({ key: "pr:" + p.id, lane: "failed", kind: "pr", word: "Check failed", projectId: p.project_id, at: p.updated_at ?? p.opened_at ?? "",
        title, detail: by ?? null, route, taskId: p.task_id ?? undefined });
    } else if (p.state === "merged" && p.merged_at && now - Date.parse(p.merged_at) < DONE_FOR) {
      if (p.task_id) merged.add(p.task_id);
      out.push({ key: "pr:" + p.id, lane: "done", kind: "pr", word: "Merged", projectId: p.project_id, at: p.merged_at, title, detail: by ?? null, route });
    }
  }
  for (const t of Object.values(tasks)) {
    const item = (lane: InboxLane, word: string): InboxItem => ({
      key: "worker:" + t.id, lane, kind: "worker", word, projectId: t.project_id, at: lane === "running" ? t.created_at : t.updated_at,
      title: t.title, detail: t.state_note ?? null, route: { name: "task", id: t.id }, taskId: t.id, task: t,
    });
    switch (t.state) {
      case "running": out.push(item("running", "Running")); break;
      // A worker waiting on a decision is reached through that decision; with none open for you, the coordinator has it.
      case "needs_decision": if (!asked.has(t.id)) out.push(item("running", "With the coordinator")); break;
      case "blocked": if (!asked.has(t.id)) out.push(item("needs", "Stuck")); break;
      case "failed": out.push(item("failed", "Failed")); break;
      // Its merged pull request already says it.
      case "done": if (!merged.has(t.id) && now - Date.parse(t.updated_at) < DONE_FOR) out.push(item("done", "Done")); break;
      default: break;
    }
  }
  return out.filter((i) => !hidden.has(i.projectId))
    .sort((a, b) => LANES.indexOf(a.lane) - LANES.indexOf(b.lane)
      // A memory holds nobody up, so it comes after what does.
      || (a.lane === "needs" ? Number(a.kind === "memory") - Number(b.kind === "memory") : 0)
      || (a.lane === "needs" || a.lane === "running" ? a.at.localeCompare(b.at) : b.at.localeCompare(a.at)) || a.key.localeCompare(b.key));
}

export function matches(i: InboxItem, f: InboxFilter): boolean {
  return f === "all" || (f === "failed" ? i.lane === "failed" : i.lane === "needs" && i.kind === f);
}

/** "3 need you · 4 running · 1 failed", leaving out what is zero. */
export function inboxSummary(items: InboxItem[], projects?: number): string {
  const n = (l: InboxLane) => items.filter((i) => i.lane === l).length;
  const needs = n("needs"), running = n("running"), failed = n("failed");
  const parts = [needs && `${needs} ${needs === 1 ? "needs" : "need"} you`, running && `${running} running`, failed && `${failed} failed`].filter(Boolean);
  if (!parts.length) return "Nothing needs you.";
  return parts.join(" · ") + (projects && projects > 1 ? ` across ${projects} projects` : "");
}
