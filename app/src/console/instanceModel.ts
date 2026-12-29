// The instance admin's pages (Instance.tsx) in words: sizes, the health line, alarm sections, how long
// something has lasted, and the fleet as rows of a tree. Pure, so each rule is tested on its own.
import type { Tone } from "../ui";
import type { AlarmCounts, InstanceAlarm, InstanceFleet, InstanceNode, InstanceOrg, InstanceRuntime, RuntimeMap } from "./api";
import { deletingText } from "./model";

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

/** A `deleting` runtime's tries in words, for the fleet. */
export function deletingNote(r: Pick<InstanceRuntime, "delete_attempts" | "last_delete_attempt_at">, now = Date.now()): string {
  return deletingText(r.delete_attempts, r.last_delete_attempt_at, now);
}

/** Only a Quark Cloud administrator may forget a `deleting` runtime, and only once a try has failed. */
export function canRemoveAnyway(r: Pick<InstanceRuntime, "status" | "delete_attempts">): boolean {
  return r.status === "deleting" && (r.delete_attempts ?? 0) >= 1;
}

/** A runtime's state in a word. */
export function runtimeWord(r: Pick<InstanceRuntime | RuntimeMap, "status" | "state" | "wake_error">): { state: "busy" | "done" | "idle" | "needs" | "queued" | "failed"; word: string } {
  if (r.status === "deleting") return { state: "queued", word: "Deleting" };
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
    // "crashed" is the Quark Cluster's word for a machine that died; "failed" an older one's.
    case "crashed": case "failed": return { state: "failed", word: "Down" };
    case "reverting": return { state: "busy", word: "Repairing" };
    default: return { state: "idle", word: state ? state[0].toUpperCase() + state.slice(1) : "Not known" };
  }
}

/** A node's condition in a word, from readiness and the alarm thresholds. */
export function nodeWord(n: InstanceNode, crit = 90): { state: "done" | "warn" | "failed" | "idle"; word: string } {
  if (n.ready === false) return { state: "failed", word: "Not ready" };
  if (n.held) return { state: "warn", word: "No new wakes" };
  if ((n.memory.percent ?? 0) >= crit) return { state: "warn", word: "Memory pressure" };
  if ((n.disk.percent ?? 0) >= crit) return { state: "warn", word: "Disk filling" };
  if (n.ready == null) return { state: "idle", word: "Not known" };
  return { state: "done", word: "Ready" };
}

/** What an admin may do about a node's wakes: only a node runtimes wake on can be stopped, and only a stopped one allowed again. */
export function wakeAction(n: InstanceNode): "stop" | "allow" | null { return n.held ? "allow" : n.takes_runtimes ? "stop" : null; }

/** Whether stopping wakes on `n` would leave no node taking them. */
export function onlyWakeNode(n: InstanceNode, nodes: InstanceNode[]): boolean {
  return !nodes.some((x) => x.name !== n.name && x.taking_wakes && !x.held);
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
  // A runtime being deleted may still run on the node and use its memory.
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
  // A deletion that has failed at least once needs an administrator's eye; the first try still running does not.
  for (const o of f.orgs) for (const r of o.runtimes) {
    if (r.status === "deleting" && (r.delete_attempts ?? 0) >= 1) { orgs.add(o.id); runtimes.add(r.id); }
  }
  return { orgs, runtimes };
}

/** Whether a fleet row matches what was typed: org, person, login or project name. */
export function matches(q: string, ...words: (string | null | undefined)[]): boolean {
  const s = q.trim().toLowerCase();
  return !s || words.some((w) => !!w && w.toLowerCase().includes(s));
}

/** One health check on Overview, from what the fleet answer already holds. */
export interface Check { group: "cluster" | "cloud"; name: string; state: "done" | "warn" | "failed" | "idle"; word: string; detail: string }

/** Why there are no node numbers, in a sentence; "" when there are. */
export function metricsNote(f: Pick<InstanceFleet, "metrics">): string {
  if (f.metrics.ok) return "";
  return f.metrics.set_up === false
    ? "Monitoring isn't set up on this Quark Cluster, so nodes' CPU, memory and disk aren't shown."
    : f.metrics.problem || "The Quark Cluster's metrics didn't answer.";
}

/** The checks the fleet answer can make today: the Quark Cluster's gateway, nodes, scheduling and metrics, and
 *  Quark Cloud's own database (it answered) and runtimes' releases. */
export function checks(f: InstanceFleet): Check[] {
  const t = f.totals;
  const out: Check[] = [];
  out.push(f.cluster_reachable
    ? { group: "cluster", name: "Gateway", state: "done", word: "Passing", detail: "Answering Quark Cloud" }
    : { group: "cluster", name: "Gateway", state: "failed", word: "Failing", detail: "Not answering: runtimes can't wake or be listed" });
  out.push(!t.nodes
    ? { group: "cluster", name: "Nodes", state: "warn", word: "Not known", detail: "No nodes reported" }
    : t.nodes_ready < t.nodes
      ? { group: "cluster", name: "Nodes", state: "warn", word: "Degraded", detail: `${t.nodes_ready} of ${t.nodes} ready` }
      : { group: "cluster", name: "Nodes", state: "done", word: "Passing", detail: `${t.nodes} of ${t.nodes} ready` });
  if (t.unschedulable != null) {
    out.push(t.unschedulable > 0
      ? { group: "cluster", name: "Room to start", state: "warn", word: "Waiting", detail: `${t.unschedulable} waiting for room on a node` }
      : { group: "cluster", name: "Room to start", state: "done", word: "Passing", detail: "Nothing waiting for room" });
  }
  out.push(f.metrics.ok
    ? { group: "cluster", name: "Metrics", state: "done", word: "Passing", detail: "Prometheus answering" }
    : f.metrics.set_up === false
      ? { group: "cluster", name: "Metrics", state: "idle", word: "Not set up", detail: "No Prometheus on this Quark Cluster" }
      : { group: "cluster", name: "Metrics", state: "warn", word: "Missing", detail: f.metrics.problem || "Prometheus not answering" });
  out.push({ group: "cloud", name: "Database", state: "done", word: "Passing", detail: "Answering" });
  const versions = f.orgs.flatMap((o) => o.runtimes).filter((r) => r.status !== "deleting").map((r) => r.version).filter((v): v is string => !!v);
  if (versions.length) {
    const counts = new Map<string, number>();
    for (const v of versions) counts.set(v, (counts.get(v) ?? 0) + 1);
    const [top, n] = [...counts.entries()].sort((a, b) => b[1] - a[1] || b[0].localeCompare(a[0]))[0];
    out.push({ group: "cloud", name: "Releases", state: "done", word: "Passing", detail: counts.size === 1 ? `Every runtime on ${top}` : `${n} of ${versions.length} runtimes on ${top}; the rest move as they wake` });
  }
  return out;
}

/** "8 of 9 pass"; checks for what isn't set up don't count. */
export function checksLine(list: Check[]): string {
  const run = list.filter((c) => c.state !== "idle");
  const ok = run.filter((c) => c.state === "done").length;
  return `${ok} of ${run.length} pass`;
}

/** One line in Overview's Recent events: alarms opening and clearing, newest first. */
export interface FleetEvent { at: string; tone: Tone; text: string; sub: string }

export function events(f: InstanceFleet, limit = 8): FleetEvent[] {
  const out: FleetEvent[] = [];
  for (const a of f.alarms) {
    if (!a.since) continue;
    out.push({ at: a.since, tone: a.state === "needs" ? "needs-you" : a.state === "warn" ? "parked" : "busy", text: a.title, sub: a.place });
  }
  for (const a of f.repaired) {
    if (!a.cleared_at) continue;
    out.push({ at: a.cleared_at, tone: "ready", text: `Repaired: ${a.title}`, sub: a.place });
  }
  return out.sort((a, b) => b.at.localeCompare(a.at)).slice(0, limit);
}
