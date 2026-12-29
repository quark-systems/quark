// What the console shows about a Project's runtime, from Quark Cloud's record and what the Quark
// Cluster reports right now. Kept apart from the screens so it is tested on its own (model.test.ts).
import type { CloudCluster, LiveCluster, OrgMember } from "./api";

export type PillState = "busy" | "needs" | "done" | "queued" | "failed" | "idle";
export type Filter = "all" | "running" | "asleep" | "attention";

/** A core heartbeats every 30 s; longer than this and it isn't reporting. */
const REPORTING_WITHIN_MS = 2 * 60_000;

export interface ClusterRow {
  id: string;
  name: string;
  state: PillState;
  stateLabel: string;
  filter: Exclude<Filter, "all">;
  owner: string;
  hosts: string;
  used: string;
  version: string;
  /** On an older image than the Quark Cluster now runs: it can be upgraded. */
  outdated: boolean;
  /** Why it needs attention, for the banner under the table. */
  problem?: string;
  /** Failed deletion tries so far, and the last one, when it is being deleted. */
  deleteAttempts?: number;
  lastDeleteAttempt?: string | null;
  /** Its status is `deleting`. */
  deleting?: boolean;
}

/** What a `deleting` runtime says about its tries: nothing about a failure before the first one, then
 *  how long it has been trying. No "try again" here: that stands only where a Try again button is. */
export function deletingText(attempts: number | undefined, last: string | null | undefined, now = Date.now()): string {
  if ((attempts ?? 0) >= 1) {
    return `Quark Cloud keeps trying to delete this runtime.${last ? ` Last try was ${when(last, now).toLowerCase()}.` : ""}`;
  }
  return "This runtime is being deleted.";
}

/** Whether a row needs attention. A deletion still on its first try does not:
 *  it counts only once a try has failed. */
export function needsAttention(r: ClusterRow): boolean {
  return r.filter === "attention" && !(r.deleting && (r.deleteAttempts ?? 0) < 1);
}

/** A delete that did not finish: 502 `delete_unfinished` (it goes on by itself) or 404 (already gone). */
export function deleteOutcome(e: unknown): "unfinished" | "gone" | null {
  if (!(e instanceof Error) || !("code" in e) || !("status" in e)) return null;
  const err = e as { code: string | null; status: number };
  if (err.status === 502 && err.code === "delete_unfinished") return "unfinished";
  if (err.status === 404) return "gone";
  return null;
}

export function when(ts: string | null | undefined, now: number): string {
  const t = ts ? Date.parse(ts) : NaN;
  if (!isFinite(t)) return "—";
  const m = Math.round((now - t) / 60_000);
  if (m < 1) return "Now";
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  if (h < 24) return `${h} h ago`;
  const d = Math.round(h / 24);
  return d === 1 ? "Yesterday" : `${d} days ago`;
}

function hostsText(live: LiveCluster | undefined): string {
  const hosts = live?.worker_hosts;
  if (!hosts) return "Coordinator host";
  if (hosts.length === 0) return "Coordinator host";
  const awake = hosts.filter((h) => h.state === "running").length;
  const n = hosts.length;
  return `Coordinator host · ${awake} of ${n} worker host${n === 1 ? "" : "s"} awake`;
}

export function clusterRow(c: CloudCluster, live: LiveCluster | undefined, members: OrgMember[], now = Date.now()): ClusterRow {
  const owner = members.find((m) => m.user.id === c.created_by)?.user;
  const base = {
    id: c.id,
    name: c.name,
    owner: owner ? owner.name : "—",
    hosts: hostsText(live),
    version: c.version ?? "—",
    outdated: live?.current === false,
  };
  if (c.status === "pending") {
    return { ...base, state: "queued", stateLabel: "Starting", filter: "running", used: "—", hosts: "Coordinator host" };
  }
  if (c.status === "failed") {
    return { ...base, state: "failed", stateLabel: "Couldn't start", filter: "attention", used: "—", hosts: "—",
      problem: "Quark couldn't start it. Delete it and start it again." };
  }
  if (c.status === "deleting") {
    // Calm, not an error: Quark Cloud keeps trying by itself. Only a failed try says so.
    return { ...base, state: "queued", stateLabel: "Deleting", filter: "attention", used: when(c.last_seen, now), hosts: "—", outdated: false, deleting: true,
      problem: deletingText(c.delete_attempts, c.last_delete_attempt_at, now),
      deleteAttempts: c.delete_attempts ?? 0, lastDeleteAttempt: c.last_delete_attempt_at ?? null };
  }
  const seen = c.last_seen ? Date.parse(c.last_seen) : NaN;
  const reporting = isFinite(seen) && now - seen < REPORTING_WITHIN_MS;
  const state = live?.state ?? null;
  if (live?.wake_error) {
    return { ...base, state: "failed", stateLabel: "Can't wake", filter: "attention", used: when(c.last_seen, now), problem: live.wake_error };
  }
  if (state === "suspended") {
    return { ...base, state: "idle", stateLabel: "Asleep", filter: "asleep", used: when(c.last_seen, now) };
  }
  if (state === "running" || (state === null && reporting)) {
    if (reporting) return { ...base, state: "busy", stateLabel: "Running", filter: "running", used: "Now" };
    return { ...base, state: "needs", stateLabel: "Waking", filter: "running", used: when(c.last_seen, now) };
  }
  return { ...base, state: "failed", stateLabel: "Not reporting", filter: "attention", used: when(c.last_seen, now),
    problem: c.last_seen
      ? `Its core last reported ${when(c.last_seen, now).toLowerCase()} and the Quark Cluster doesn't say it's asleep.`
      : "Its core has never reported to Quark Cloud." };
}

export function summary(rows: ClusterRow[]): string {
  const n = (f: ClusterRow["filter"]) => rows.filter((r) => r.filter === f).length;
  const parts = [`${rows.length} runtime${rows.length === 1 ? "" : "s"}`, `${n("running")} running`, `${n("asleep")} asleep`];
  if (n("attention")) parts.push(`${n("attention")} need${n("attention") === 1 ? "s" : ""} attention`);
  return parts.join(" · ");
}

export function matches(r: ClusterRow, filter: Filter, query: string): boolean {
  if (filter !== "all" && r.filter !== filter) return false;
  const q = query.trim().toLowerCase();
  return !q || [r.name, r.owner, r.id].some((s) => s.toLowerCase().includes(q));
}

/** Awake time as people read it: "42 min", "3.5 h", "120 h". */
export function hours(h: number | undefined): string {
  if (!h) return "0 h";
  if (h < 1) return `${Math.max(1, Math.round(h * 60))} min`;
  return h < 10 ? `${h.toFixed(1)} h` : `${Math.round(h)} h`;
}
