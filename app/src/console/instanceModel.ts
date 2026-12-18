// The instance admin's pages (Instance.tsx) in words: sizes, the health line, alarm sections, how long
// something has lasted, and the fleet as rows of a tree. Pure, so each rule is tested on its own.
import type { AlarmCounts, InstanceAlarm, InstanceFleet, InstanceNode, InstanceOrg, InstanceRuntime } from "./api";

/** "384 GiB", "1.9 TiB", "512 MiB"; a dash when not known. */
export function bytes(n: number | null | undefined): string {
  if (n == null || !isFinite(n)) return "—";
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
  let i = 0, v = n;
  while (v >= 1024 && i < units.length - 1) { v /= 1024; i++; }
  return `${v >= 100 || i === 0 ? Math.round(v) : Math.round(v * 10) / 10} ${units[i]}`;
}

/** "12m", "3h 5m", "2d 4h": how long from `from` to `now`. */
export function lasted(from: string | null | undefined, now = Date.now()): string {
  const t = from ? Date.parse(from) : NaN;
  if (!isFinite(t)) return "";
  const m = Math.max(0, Math.round((now - t) / 60_000));
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return m % 60 ? `${h}h ${m % 60}m` : `${h}h`;
  const d = Math.floor(h / 24);
  return h % 24 ? `${d}d ${h % 24}h` : `${d}d`;
}

/** "09:42", today; else "Dec 17, 09:42". */
export function clock(ts: string | null | undefined, now = Date.now()): string {
  const t = ts ? Date.parse(ts) : NaN;
  if (!isFinite(t)) return "";
  const d = new Date(t);
  const time = d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  return d.toDateString() === new Date(now).toDateString() ? time : `${d.toLocaleDateString(undefined, { month: "short", day: "numeric" })}, ${time}`;
}

/** Alarms an admin snoozed are listed but not counted. */
export function counted(a: InstanceAlarm): boolean { return !a.snoozed_until; }

/** The one sentence at the top of Overview. */
export function healthLine(c: AlarmCounts): string {
  const parts: string[] = [];
  if (c.needs) parts.push(c.needs === 1 ? "1 problem needs you." : `${c.needs} problems need you.`);
  if (c.busy) parts.push(c.busy === 1 ? "1 repair is running by itself." : `${c.busy} repairs are running by themselves.`);
  if (c.warn) parts.push(c.warn === 1 ? "1 thing is being watched." : `${c.warn} things are being watched.`);
  if (!parts.length) return "Everything is healthy.";
  return `${parts.join(" ")} Everything else is healthy.`;
}

/** The worst state among counted alarms: what the health line and the nav foot show. */
export function worst(c: AlarmCounts | null | undefined): "needs" | "busy" | "warn" | "ok" {
  if (!c) return "ok";
  return c.needs ? "needs" : c.busy ? "busy" : c.warn ? "warn" : "ok";
}

/** Who sees what while it repairs, and when it comes to the admin, in one line. */
export function alarmNote(a: InstanceAlarm, now = Date.now()): string {
  const bits = [a.note];
  if (a.told === "owner" && a.state !== "done") bits.push("The runtime's owner was told first.");
  if (a.escalates_at && a.state === "busy") bits.push(`Comes to you if not done by ${clock(a.escalates_at, now)}.`);
  if (a.snoozed_until) bits.push(`Snoozed until ${clock(a.snoozed_until, now)}.`);
  return bits.filter(Boolean).join(" ");
}

/** "for 25m", or for a repaired one when it cleared. */
export function alarmWhen(a: InstanceAlarm, now = Date.now()): string {
  if (a.state === "done") return clock(a.cleared_at, now);
  const l = lasted(a.since, now);
  return l ? `for ${l}` : "";
}

/** Needs you first, then repairs, then watching; the oldest first in each. */
export function sortAlarms(list: InstanceAlarm[]): InstanceAlarm[] {
  const rank = { needs: 0, busy: 1, warn: 2, done: 3 } as const;
  return [...list].sort((a, b) => rank[a.state] - rank[b.state] || (a.since ?? "").localeCompare(b.since ?? ""));
}

/** A runtime by its owner's name: the one thing a person knows it by. */
export function runtimeName(r: Pick<InstanceRuntime, "owner" | "id">): string {
  return r.owner?.name || (r.owner?.login ? `@${r.owner.login}` : r.id);
}

/** A runtime's state in a word. */
export function runtimeWord(r: Pick<InstanceRuntime, "status" | "state" | "wake_error">): { state: "busy" | "done" | "idle" | "needs" | "queued" | "failed"; word: string } {
  if (r.status === "pending") return { state: "queued", word: "Starting" };
  if (r.status === "failed") return { state: "failed", word: "Couldn't start" };
  if (r.status === "stopped") return { state: "idle", word: "Stopped" };
  if (r.wake_error) return { state: "busy", word: "Can't wake" };
  switch (r.state) {
    case "running": return { state: "done", word: "Awake" };
    case "suspended": return { state: "idle", word: "Asleep" };
    case "suspending": return { state: "busy", word: "Going to sleep" };
    case "resuming": return { state: "busy", word: "Waking" };
    case null: case undefined: return { state: "idle", word: "Not known" };
    default: return { state: "idle", word: r.state[0].toUpperCase() + r.state.slice(1) };
  }
}

/** A worker host's state in a word. */
export function hostWord(state: string): { state: "busy" | "done" | "idle" | "failed"; word: string } {
  switch (state) {
    case "running": return { state: "done", word: "Awake" };
    case "suspended": return { state: "idle", word: "Asleep" };
    case "suspending": return { state: "busy", word: "Going to sleep" };
    case "resuming": return { state: "busy", word: "Waking" };
    case "failed": return { state: "failed", word: "Down" };
    default: return { state: "idle", word: state ? state[0].toUpperCase() + state.slice(1) : "Not known" };
  }
}

/** A node's condition in a word, from readiness and the alarm thresholds. */
export function nodeWord(n: InstanceNode, crit = 90): { state: "done" | "warn" | "failed" | "idle"; word: string } {
  if (n.ready === false) return { state: "failed", word: "Not ready" };
  if ((n.memory.percent ?? 0) >= crit) return { state: "warn", word: "Memory pressure" };
  if ((n.disk.percent ?? 0) >= crit) return { state: "warn", word: "Disk filling" };
  if (n.ready == null) return { state: "idle", word: "Not known" };
  return { state: "done", word: "Ready" };
}

/** Each org keeps one colour on every node: its place in the org list. "other" (what no org owns) is grey. */
export function orgGroups(orgs: Pick<InstanceOrg, "id">[]): Map<string, number> {
  const m = new Map<string, number>();
  orgs.forEach((o, i) => m.set(o.id, i % 5));
  m.set("other", 5);
  return m;
}

/** "6 runtimes, 4 worker hosts". */
export function holds(n: InstanceNode, f: InstanceFleet): string {
  const rts = f.orgs.flatMap((o) => o.runtimes).filter((r) => n.runtimes.includes(r.id));
  const awake = rts.length;
  if (!awake) return n.system_bytes ? "System only" : "Nothing yet";
  return awake === 1 ? "1 runtime" : `${awake} runtimes`;
}

/** Whether an org, runtime or host has something wrong, for the "Needs attention" filter. */
export function troubled(f: InstanceFleet): { orgs: Set<string>; runtimes: Set<string> } {
  const orgs = new Set<string>(), runtimes = new Set<string>();
  for (const a of f.alarms) {
    if (!counted(a) || a.state === "done") continue;
    if (a.org) orgs.add(a.org);
    if (a.runtime) runtimes.add(a.runtime);
  }
  return { orgs, runtimes };
}

/** Whether a fleet row matches what was typed: org, person, login or project name. */
export function matches(q: string, ...words: (string | null | undefined)[]): boolean {
  const s = q.trim().toLowerCase();
  return !s || words.some((w) => !!w && w.toLowerCase().includes(s));
}
