// The dispatch queue as the app shows it: which tasks wait and why, who is running on which account,
// what finished today, and how many waited over the last hours. The daemon serves the holds and the
// backlog; the tasks and accounts are the store's.
import type { Account, DispatchQueue, ProjectQueue, QueueControls, Task } from "./api";
import type { Slot, SparkBar } from "./ui";
import type { PillState } from "./ui";
import { harnessMark } from "./components/WorkerCard";
import { href } from "./nav";
import { isActive } from "./util";

export interface Waiting { task: Task; why: string; needsAgent: boolean }

/** What a slot's worker is doing; a parked worker is stopped, so it holds no slot. */
const SLOT: Partial<Record<Task["state"], [PillState, string]>> = {
  running: ["busy", "running"], needs_decision: ["needs", "needs you"], blocked: ["warn", "blocked"], paused: ["idle", "paused"], in_review: ["done", "in review"],
};

export interface Track { key: string; harness: string; label: string; slots: Slot[]; held: boolean; note: string }

export interface QueueView {
  waiting: Waiting[];
  tracks: Track[];
  running: number;
  finished: Task[];
  /** Accounts with nothing left, that work could otherwise run under. */
  spent: number;
}

const ESCALATED = /^waiting for its agent to be chosen:?\s*/i;
const sentence = (s: string) => (s ? s[0].toUpperCase() + s.slice(1) : s);

export function queueView(tasks: Task[], accounts: Account[], now: Date): QueueView {
  const live = tasks.filter((t) => !t.cleared_at);
  const waiting = live.filter((t) => t.state === "queued").sort((a, b) => a.created_at.localeCompare(b.created_at))
    .map((task) => {
      const note = task.state_note ?? "";
      const needsAgent = ESCALATED.test(note);
      return { task, needsAgent, why: sentence(note.replace(ESCALATED, "")) || "Waiting for a worker" };
    });

  const usable = accounts.filter((a) => a.enabled !== false && a.launchable);
  const tracks = new Map<string, Track>();
  const track = (harness: string, account?: Account): Track => {
    const key = account?.id ?? harness;
    let t = tracks.get(key);
    if (!t) {
      const name = harnessMark(harness).name;
      const left = account?.quota.remaining_percent;
      const held = !!account && out(account);
      t = {
        key, harness, slots: [], held, label: account && !account.default ? `${name}, ${account.label}` : name,
        note: held ? `Quota used up${until(account, now)}` : left != null ? `${Math.round(left)}% of its quota left` : "",
      };
      tracks.set(key, t);
    }
    return t;
  };
  let running = 0;
  for (const task of live) {
    const slot = SLOT[task.state];
    if (!slot || !isActive(task.state) || task.parked_at) continue;
    running++;
    track(task.harness ?? "unknown", accounts.find((a) => a.id === task.account_id))
      .slots.push({ state: slot[0], label: `${task.title}, ${slot[1]}`, href: href({ name: "task", id: task.id }) });
  }
  // An account that ran out holds work back even with nothing on it.
  const spent = usable.filter(out);
  for (const a of spent) track(a.harness, a);
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  return {
    waiting, running, spent: spent.length,
    tracks: [...tracks.values()].sort((a, b) => Number(b.held) - Number(a.held) || b.slots.length - a.slots.length || a.label.localeCompare(b.label)),
    finished: tasks.filter((t) => t.state === "done" && Date.parse(t.updated_at) >= today).sort((a, b) => b.updated_at.localeCompare(a.updated_at)),
  };
}

const out = (a: Account) => a.quota.state === "known" && a.quota.remaining_percent != null && a.quota.remaining_percent <= 0;

/** " until 6:00 PM", from the window that ran out. */
function until(a: Account, now: Date): string {
  const resets = a.quota.windows.filter((w) => (w.percent_remaining ?? 1) <= 0 && w.resets_at).map((w) => Date.parse(w.resets_at!)).filter((t) => t > now.getTime());
  if (!resets.length) return "";
  const at = new Date(Math.max(...resets));
  const day = at.toDateString() === now.toDateString() ? undefined : ({ weekday: "short" } as const);
  return ` until ${at.toLocaleString(undefined, { ...day, hour: "numeric", minute: "2-digit" })}`;
}

const clock = (at: string) => new Date(at).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });

export function backlogBars(backlog: DispatchQueue["backlog"]): { bars: SparkBar[]; most: number; from: string } {
  return {
    bars: backlog.map((b) => ({ n: b.waiting, label: `${clock(b.at)}, ${b.waiting} waiting` })),
    most: Math.max(0, ...backlog.map((b) => b.waiting)),
    from: backlog.length ? clock(backlog[0].at) : "",
  };
}

export const controlsOf = (q: DispatchQueue | null, pid: string): ProjectQueue =>
  q?.projects.find((p) => p.project_id === pid) ?? { project_id: pid, paused: false, max_workers: null };

/** Pause or resume every project, keeping the machine limit the
 * queue already knows. Absent (an older daemon's answer) stays
 * absent, so the server keeps its stored limit. */
export function globalPauseControls(q: DispatchQueue): QueueControls {
  return { paused: !q.paused, machine_max_workers: q.machine_max_workers ?? undefined };
}
