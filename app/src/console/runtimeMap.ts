// One runtime as columns of agents, for its live map and its tree (RuntimePage.tsx): what state each
// worker host is in, which workers it holds, what waits, and the lines between them. Pure, so each
// rule is tested on its own.
import { harnessMark } from "../components/WorkerCard/harnessMarks";
import type { MapLink, PillState, Tone } from "../ui";
import type { MapHost, MapWorker, RuntimeMap, RuntimeMemory } from "./api";
import { bytes, hostWord } from "./instanceModel";

/** Each project keeps one colour: its place in the runtime's list. The last colour is for one no longer listed. */
export function projectGroups(m: Pick<RuntimeMap, "projects">): Map<string, number> {
  return new Map(m.projects.map((p, i) => [p.id, i % 5]));
}

export interface HostState { state: PillState; word: string; note: string | null }

/** A worker host in a word. What the Quark Cluster says of its machine comes first; what the runtime last said
 *  of it adds whether they are connected, and what the repair is doing. `awake`: the runtime is up to say so. */
export function hostState(h: MapHost, awake: boolean): HostState {
  const reason = h.reason ? h.reason[0].toUpperCase() + h.reason.slice(1) + (/[.!?]$/.test(h.reason) ? "" : ".") : null;
  const repairing = !!h.reason?.startsWith("repairing");
  if (h.state && h.state !== "running") {
    const w = hostWord(h.state);
    return w.state === "failed" && awake && repairing ? { state: "busy", word: "Repairing", note: reason } : { ...w, note: w.state === "failed" && awake ? reason : null };
  }
  // Only the runtime can say the rest, and one that sleeps says nothing new.
  if (awake) {
    switch (h.health) {
      case "unreachable": return repairing ? { state: "busy", word: "Repairing", note: reason } : { state: "busy", word: "Connecting", note: reason };
      case "degraded": return { state: "warn", word: "Degraded", note: reason };
      case "asleep": return h.state ? { state: "done", word: "Awake", note: null } : { state: "idle", word: "Asleep", note: null };
      case "healthy": return { state: "done", word: "Awake", note: null };
    }
  }
  return h.state ? { state: "done", word: "Awake", note: null } : { state: "idle", word: "Not known", note: null };
}

/** A worker's state in a word, with its tone. */
export function workerWord(w: Pick<MapWorker, "state" | "parked">, runs = true): { tone: Tone; word: string } {
  switch (w.state) {
    case "needs_decision": return { tone: "needs-you", word: "needs a person" };
    case "blocked": return { tone: "needs-you", word: "blocked" };
    case "queued": return { tone: "parked", word: "waiting" };
    case "paused": return { tone: "parked", word: "paused" };
    case "in_review": return { tone: w.parked ? "parked" : "ready", word: "in review" };
    case "running": return !runs ? { tone: "idle", word: "stopped" } : w.parked ? { tone: "parked", word: "parked" } : { tone: "busy", word: "working" };
    default: return { tone: "idle", word: "not known" };
  }
}

export interface MapChip { id: string; name: string; project: string; group: number; tone: Tone; detail: string; asks: boolean; faded: boolean; coordinator?: boolean; worker?: MapWorker }
export interface MapColumn {
  key: string; name: string; host: MapHost | null; state: HostState; meta: string;
  cpu: number | null; memory: number | null; heading: string; foot: string; look: "awake" | "asleep" | "trouble"; chips: MapChip[];
}

/** The sizes an admin may pick for a runtime, in GiB: the default, the usual larger ones, the most there is, and the one it has. */
export function memoryChoices(m: RuntimeMemory): number[] {
  const sizes = [16, 24, 32, 48, 64, 96, 128].filter((g) => g > m.default_gib && g < m.max_gib);
  return [...new Set([m.default_gib, ...sizes, m.max_gib, m.gib])].sort((a, b) => a - b);
}

const percent = (used: number, total: number) => (total > 0 ? (100 * used) / total : null);
/** A node by the part of its name that tells it from others: cloud names carry their whole domain. */
const shortNode = (n: string | null) => n?.split(".")[0] ?? null;
const plural = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;
const agent = (harness: string | null | undefined) => (harness ? harnessMark(harness).name : "Agent");

/** The runtime itself, then each worker host, with the agents on them; `project` leaves only that one's. */
export function columns(m: RuntimeMap, runtime: { state: PillState; word: string }, project: string | null = null): MapColumn[] {
  const groups = projectGroups(m);
  const awake = m.state === "running";
  const of = (id: string) => groups.get(id) ?? 5;
  const placed = m.workers.filter((w) => w.state !== "queued" && (!project || w.project === project));
  const chip = (w: MapWorker, runs: boolean): MapChip => {
    const s = workerWord(w, runs);
    return { id: w.id, name: w.title, project: w.project, group: of(w.project), tone: s.tone, detail: `${agent(w.harness)} · ${s.word}`, asks: s.tone === "needs-you", faded: !runs, worker: w };
  };
  const coordinators: MapChip[] = m.projects.filter((p) => !project || p.id === project).map((p) => {
    // A project that needs its person shows it on its coordinator, which is who they talk to.
    const asks = p.activity === "needs_you";
    const s: { tone: Tone; word: string } = asks ? { tone: "needs-you", word: "needs a person" }
      : !awake ? { tone: "idle", word: "asleep" } : p.activity === "working" ? { tone: "busy", word: "working" } : { tone: "idle", word: "idle" };
    return { id: `coordinator:${p.id}`, name: p.name, project: p.id, group: of(p.id), ...{ tone: s.tone, detail: `${agent(p.agents?.[0])} · ${s.word}` }, asks, faded: !awake, coordinator: true };
  });
  const known = new Set(m.worker_hosts.map((h) => h.id).filter(Boolean));
  // On the runtime itself, or on a host nobody lists any more.
  const here = placed.filter((w) => !w.host).map((w) => chip(w, awake));
  const out: MapColumn[] = [{
    key: "runtime", name: "Runtime", host: null, state: { ...runtime, note: null }, look: awake ? "awake" : "asleep",
    meta: [m.core ? bytes(m.core.memory_total_bytes) : null, shortNode(m.node)].filter(Boolean).join(" · "),
    cpu: awake && m.core ? 100 * m.core.cpu : null, memory: awake && m.core ? percent(m.core.memory_used_bytes, m.core.memory_total_bytes) : null,
    heading: "Coordinators", chips: [...coordinators, ...here],
    foot: here.length ? `${plural(coordinators.length, "coordinator")}, ${plural(here.length, "worker")}` : plural(coordinators.length, "coordinator"),
  }];
  const lost: MapHost[] = [...new Set(placed.map((w) => w.host).filter((h): h is string => !!h && !known.has(h)))].map((id) => ({ name: id, id, state: null, node: null, health: null, reason: null, since: null, sample: null }));
  for (const h of [...m.worker_hosts, ...lost]) {
    const s = hostState(h, awake);
    const up = s.word === "Awake" || s.word === "Degraded";
    const chips = placed.filter((w) => w.host && w.host === h.id).map((w) => chip(w, up));
    out.push({
      key: `host:${h.name}`, name: h.name, host: h, state: s, look: up ? "awake" : s.state === "idle" ? "asleep" : "trouble",
      meta: [h.sample ? bytes(h.sample.memory_total_bytes) : null, shortNode(h.node)].filter(Boolean).join(" · "),
      // The last numbers of a machine that isn't up say nothing about now.
      cpu: up && h.sample ? 100 * h.sample.cpu : null, memory: up && h.sample ? percent(h.sample.memory_used_bytes, h.sample.memory_total_bytes) : null,
      heading: up ? "Workers" : "Last ran", chips, foot: chips.length ? plural(chips.length, "worker") : "No workers",
    });
  }
  return out;
}

/** From each project's coordinator to its workers on the worker hosts; dashed to a host that isn't up. A host asleep has none: nothing runs there. */
export function links(cols: MapColumn[]): MapLink[] {
  const from = new Map(cols[0]?.chips.flatMap((c, row) => (c.coordinator ? [[c.project, row] as const] : [])) ?? []);
  return cols.flatMap((c, column) => (column === 0 || c.look === "asleep" ? [] : c.chips.flatMap((w, row) => {
    const r = from.get(w.project);
    return r === undefined ? [] : [{ from: [0, r] as [number, number], to: [column, row] as [number, number], group: w.group, dashed: c.look === "trouble" }];
  })));
}

/** Workers that wait for a place, oldest first as the runtime lists them. */
export function waiting(m: Pick<RuntimeMap, "workers">, project: string | null = null): MapWorker[] {
  return m.workers.filter((w) => w.state === "queued" && (!project || w.project === project));
}

/** The "Up next" line. */
export function upNext(m: RuntimeMap, project: string | null = null): string {
  const n = waiting(m, project).length;
  if (m.status === "deleting") return "This runtime is being deleted, so nothing new starts here.";
  if (!n) return "No workers waiting.";
  const some = `${plural(n, "worker")} waiting: ${waiting(m, project).slice(0, 3).map((w) => w.title).join(", ")}${n > 3 ? ` and ${n - 3} more` : ""}.`;
  return m.state === "running" ? some : `${some} ${n === 1 ? "It starts" : "They start"} when the runtime wakes.`;
}

/** Memory on one host by project, largest first, in percent of the host. */
export function memoryByProject(m: RuntimeMap, h: MapHost): { project: string; name: string; group: number; bytes: number; percent: number }[] {
  const total = h.sample?.memory_total_bytes ?? 0;
  const groups = projectGroups(m), sum = new Map<string, number>();
  for (const w of m.workers) if (h.id && w.host === h.id && w.memory_bytes) sum.set(w.project, (sum.get(w.project) ?? 0) + w.memory_bytes);
  return total ? [...sum].map(([project, b]) => ({ project, bytes: b, percent: Math.min(100, (100 * b) / total), group: groups.get(project) ?? 5,
    name: m.projects.find((p) => p.id === project)?.name ?? "Another project" })).sort((a, b) => b.bytes - a.bytes) : [];
}

/** "3 projects · 2 worker hosts · 4 workers at work". */
export function summary(m: RuntimeMap): string {
  const at = m.state === "running" ? m.workers_running : 0;
  return [plural(m.projects.length, "project"), plural(m.worker_hosts.length, "worker host"), `${plural(at, "worker")} at work`].join(" · ");
}
