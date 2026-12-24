// What happened over a stretch of time, folded from the activity timeline: bars for how much and when,
// and what needs you, what failed and what got done. Pure, so it is easy to test.
import type { ActivityEntry, ActivityRef } from "./api";
import type { SparkBar } from "./ui/EventSpark";

export interface RecapItem {
  key: string; projectId: string; at: string; text: string;
  /** What it is about: where its button goes. */
  ref: ActivityRef | null;
  taskId: string | null;
  /** A worker that cannot go on by itself, with no question to answer. */
  stuck?: boolean;
}
export interface Recap { events: number; bars: SparkBar[]; needs: RecapItem[]; failed: RecapItem[]; done: RecapItem[] }

/** Whether the thing an entry asked about still waits on you. */
export type StillOpen = (r: ActivityRef) => boolean;

// Talk and reasoning are how work happens, not something that happened.
const TALK = new Set<ActivityEntry["kind"]>(["message", "reply", "thinking", "orchestration"]);
const FAILS = new Set<ActivityEntry["kind"]>(["task_failed", "checks_failed"]);
// What a later one of these says about the same worker or pull request undoes an earlier failure.
const RECOVERS = new Set<ActivityEntry["kind"]>(["task_started", "task_done", "checks_passed", "pr_merged", "pr_closed", "task_cancelled"]);

const clock = (t: number) => new Date(t).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
const taskOf = (e: ActivityEntry) => e.refs?.find((x) => x.kind === "task")?.id ?? e.actor.task_id ?? null;
const subject = (e: ActivityEntry) => {
  const r = e.refs?.find((x) => x.kind === "pull_request" || x.kind === "task");
  return r ? r.kind + ":" + r.id : e.actor.task_id ? "task:" + e.actor.task_id : null;
};

export function sparkBars(entries: ActivityEntry[], from: number, to: number, count = 64): SparkBar[] {
  const width = Math.max(1, to - from) / count;
  const got = Array.from({ length: count }, () => ({ n: 0, failed: 0, needs: 0 }));
  for (const e of entries) {
    const b = got[Math.min(count - 1, Math.max(0, Math.floor((Date.parse(e.at) - from) / width)))];
    b.n++;
    if (e.status === "failed") b.failed++;
    if (e.status === "needs_you") b.needs++;
  }
  return got.map((b, i) => ({
    n: b.n, state: b.needs ? "needs" as const : b.failed ? "failed" as const : undefined,
    label: [`${clock(from + i * width)} to ${clock(from + (i + 1) * width)}`, `${b.n} ${b.n === 1 ? "event" : "events"}`,
      b.needs && `${b.needs} needed you`, b.failed && `${b.failed} failed`].filter(Boolean).join(", "),
  }));
}

/** `all` in any order; only what falls between `from` and `to` counts. */
export function recapOf(all: ActivityEntry[], from: string, to: string, open: StillOpen, count = 64): Recap {
  const [a, b] = [Date.parse(from), Date.parse(to)];
  const entries = all.filter((e) => { const t = Date.parse(e.at); return t >= a && t <= b && !TALK.has(e.kind); })
    .sort((x, y) => x.at.localeCompare(y.at) || x.seq - y.seq);
  const item = (e: ActivityEntry): RecapItem => ({
    key: `${e.project_id}:${e.seq}`, projectId: e.project_id, at: e.at, taskId: taskOf(e), stuck: e.kind === "task_blocked",
    text: (e.kind === "memory_proposed" && e.detail) || e.text, ref: e.refs?.[0] ?? null,
  });
  // A task counts as asking only where it is blocked, and once however often that happened.
  const asks = new Map<string, ActivityEntry>();
  for (const e of entries) {
    if (e.status !== "needs_you" || !(e.refs ?? []).some((r) => (r.kind !== "task" || e.kind === "task_blocked") && open(r))) continue;
    asks.set(e.kind === "task_blocked" ? `task:${taskOf(e)}` : String(e.seq), e);
  }
  const needs = [...asks.values()].map(item)
    // A memory holds nobody up, so it comes after what does.
    .sort((x, y) => Number(x.ref?.kind === "memory") - Number(y.ref?.kind === "memory"));

  // The last failure of each worker or pull request, unless it came right afterwards.
  const failures = new Map<string, ActivityEntry>();
  const merged = new Set(entries.filter((e) => e.kind === "pr_merged").map(taskOf).filter(Boolean));
  const done: ActivityEntry[] = [];
  const closed = new Map<string, ActivityEntry[]>();
  for (const e of entries) {
    const s = subject(e);
    if (FAILS.has(e.kind)) failures.set(s ?? String(e.seq), e);
    else if (s && RECOVERS.has(e.kind)) failures.delete(s);
    // A worker whose pull request merged is one piece of news, not two.
    if (e.kind === "pr_merged" || (e.kind === "task_done" && !merged.has(taskOf(e)))) done.push(e);
    if (e.kind === "issue_closed") closed.set(e.project_id, [...(closed.get(e.project_id) ?? []), e]);
  }
  const issues = [...closed.values()].map((list): RecapItem => {
    const last = item(list[list.length - 1]);
    return list.length === 1 ? last : { ...last, text: `Closed ${list.length} issues`, ref: { kind: "issue", id: "", label: "Issues" } };
  });
  const newest = (x: RecapItem, y: RecapItem) => y.at.localeCompare(x.at) || y.key.localeCompare(x.key);
  return {
    events: entries.length, bars: sparkBars(entries, a, b, count), needs,
    failed: [...failures.values()].map(item).sort(newest), done: [...done.map(item), ...issues].sort(newest),
  };
}

/** "31 events · 2 need you · 1 failed · 9 done". */
export function recapSummary(r: Recap): string {
  return [`${r.events} ${r.events === 1 ? "event" : "events"}`, r.needs.length && `${r.needs.length} ${r.needs.length === 1 ? "needs" : "need"} you`,
    r.failed.length && `${r.failed.length} failed`, r.done.length && `${r.done.length} done`].filter(Boolean).join(" · ");
}

/** "9:40 PM to 7:55 AM", with days when it is not all today or last night. */
export function awayRange(from: string, to: string): string {
  const [a, b] = [new Date(from), new Date(to)];
  const day = (d: Date) => d.toLocaleDateString([], { month: "short", day: "numeric" });
  const long = b.getTime() - a.getTime() > 20 * 3_600_000;
  return long ? `${day(a)}, ${clock(a.getTime())} to ${day(b)}, ${clock(b.getTime())}` : `${clock(a.getTime())} to ${clock(b.getTime())}`;
}
