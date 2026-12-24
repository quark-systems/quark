import { describe, expect, it } from "vitest";
import type { MapHost, MapWorker, RuntimeMap } from "./api";
import { columns, hostState, links, memoryByProject, memoryChoices, summary, upNext, workerWord } from "./runtimeMap";
import { onlyWakeNode, wakeAction } from "./instanceModel";
import { readRoute, routeHref } from "./route";
import type { InstanceNode } from "./api";

const G = 1024 ** 3;
const host = (h: Partial<MapHost>): MapHost => ({
  name: "w1", id: "worker-host-1", state: "running", node: "n1", health: "healthy", reason: null, since: null,
  sample: { at: "2026-12-24T10:00:00Z", cpu: 0.5, memory_used_bytes: 6 * G, memory_total_bytes: 24 * G, disk_free_bytes: 10 * G }, ...h,
});
const worker = (w: Partial<MapWorker>): MapWorker => ({
  id: "t1", project: "a", title: "Fix torque", harness: "codex", state: "running", host: "worker-host-1", parked: false, memory_bytes: 3 * G, since: null, ...w,
});
const map = (m: Partial<RuntimeMap> = {}): RuntimeMap => ({
  id: "dp_1", status: "active", state: "running", node: "n1", owner: null, org: null, version: null, last_seen: null, wake_error: null,
  core: { cpu: 0.1, memory_used_bytes: G, memory_total_bytes: 4 * G },
  projects: [{ id: "a", name: "Arm", activity: "working", last_active: null, agents: ["claude-code"] }, { id: "b", name: "Vision", activity: "needs_you", last_active: null, agents: [] }],
  worker_hosts: [host({}), host({ name: "w2", id: "worker-host-2", state: "suspended", node: null, health: "asleep" })],
  workers: [worker({}), worker({ id: "t2", project: "b", title: "Depth", state: "needs_decision" }), worker({ id: "t3", title: "Lens", host: "worker-host-2", state: "in_review", parked: true }),
    worker({ id: "t4", title: "Docs", state: "queued", host: null })],
  workers_total: 4, workers_running: 1, reported_at: "2026-12-24T10:00:00Z", at: "2026-12-24T10:00:30Z", ...m,
});
const AWAKE = { state: "done" as const, word: "Awake" };

describe("a worker host in a word", () => {
  it("puts the Quark Cluster's word first, and the repair's when there is one", () => {
    expect(hostState(host({}), true).word).toBe("Awake");
    expect(hostState(host({ state: "suspended", health: "healthy" }), true).word).toBe("Asleep");
    expect(hostState(host({ state: "crashed" }), true)).toMatchObject({ state: "failed", word: "Down" });
    expect(hostState(host({ state: "crashed", health: "unreachable", reason: "repairing it: starting a fresh worker host" }), true))
      .toEqual({ state: "busy", word: "Repairing", note: "Repairing it: starting a fresh worker host." });
    expect(hostState(host({ health: "unreachable", reason: "the relay link ended" }), true)).toMatchObject({ word: "Connecting", note: "The relay link ended." });
    expect(hostState(host({ health: "degraded", reason: "its disk is read-only" }), true)).toMatchObject({ state: "warn", word: "Degraded" });
  });
  it("falls back on the runtime's word, unless it sleeps", () => {
    expect(hostState(host({ state: null }), true).word).toBe("Awake");
    expect(hostState(host({ state: null, health: "asleep" }), true).word).toBe("Asleep");
    expect(hostState(host({ state: null, health: "healthy" }), false).word).toBe("Not known");
    // Its last word was a lost link; now it sleeps, and so does the host.
    expect(hostState(host({ state: "suspended", health: "unreachable", reason: "x" }), false)).toEqual({ state: "idle", word: "Asleep", note: null });
  });
});

describe("the map", () => {
  it("has the runtime with its coordinators, then each host with its workers", () => {
    const c = columns(map(), AWAKE);
    expect(c.map((x) => [x.name, x.look, x.heading, x.chips.map((w) => w.name)])).toEqual([
      ["Runtime", "awake", "Coordinators", ["Arm", "Vision"]], ["w1", "awake", "Workers", ["Fix torque", "Depth"]], ["w2", "asleep", "Last ran", ["Lens"]]]);
    expect(c[0].chips.map((x) => x.detail)).toEqual(["Claude Code · working", "Agent · needs a person"]);
    expect(c[1].chips.map((x) => [x.detail, x.asks])).toEqual([["Codex · working", false], ["Codex · needs a person", true]]);
    expect(c[1]).toMatchObject({ cpu: 50, memory: 25, foot: "2 workers", meta: "24 GiB · n1" });
    // A machine that sleeps uses nothing, whatever it was last seen using.
    expect(c[2]).toMatchObject({ cpu: null, memory: null, foot: "1 worker" });
  });
  it("draws lines to workers that run, dashed to a host that is down", () => {
    expect(links(columns(map(), AWAKE))).toEqual([
      { from: [0, 0], to: [1, 0], group: 0, dashed: false }, { from: [0, 1], to: [1, 1], group: 1, dashed: false }]);
    const down = columns(map({ worker_hosts: [host({ state: "crashed" })] }), AWAKE);
    expect(links(down).every((l) => l.dashed)).toBe(true);
    expect(down[1].chips[0]).toMatchObject({ faded: true, detail: "Codex · stopped" });
  });
  it("narrows to one project and keeps its colour", () => {
    const c = columns(map(), AWAKE, "b");
    expect(c.map((x) => x.chips.map((w) => w.name))).toEqual([["Vision"], ["Depth"], []]);
    expect(c[1].chips[0].group).toBe(1);
  });
  it("shows a worker on a host nobody lists, and one on the runtime itself", () => {
    const c = columns(map({ workers: [worker({ host: "gone" }), worker({ id: "t9", title: "Here", host: null })] }), AWAKE);
    expect(c.map((x) => x.name)).toEqual(["Runtime", "w1", "w2", "gone"]);
    expect(c[3].state.word).toBe("Not known");
    expect(c[0].chips.at(-1)?.name).toBe("Here");
    expect(c[0].foot).toBe("2 coordinators, 1 worker");
  });
  it("shows nothing at work in a runtime that sleeps", () => {
    const c = columns(map({ state: "suspended", worker_hosts: [host({ state: "suspended" })] }), { state: "idle", word: "Asleep" });
    expect(c.flatMap((x) => x.chips).some((x) => x.tone === "busy")).toBe(false);
    expect(links(c)).toEqual([]);
    expect(summary(map({ state: "suspended" }))).toBe("2 projects · 2 worker hosts · 0 workers at work");
  });
  it("says what waits", () => {
    expect(upNext(map())).toBe("1 worker waiting: Docs.");
    expect(upNext(map({ state: "suspended" }))).toBe("1 worker waiting: Docs. It starts when the runtime wakes.");
    expect(upNext(map(), "b")).toBe("No workers waiting.");
    const five = Array.from({ length: 5 }, (_, i) => worker({ id: `q${i}`, title: `T${i}`, state: "queued", host: null }));
    expect(upNext(map({ workers: five }))).toBe("5 workers waiting: T0, T1, T2 and 2 more.");
  });
  it("adds up memory by project", () => {
    const m = map();
    expect(memoryByProject(m, m.worker_hosts[0]).map((x) => [x.name, x.percent])).toEqual([["Arm", 12.5], ["Vision", 12.5]]);
    expect(memoryByProject(m, host({ sample: null }))).toEqual([]);
  });
  it("names a parked worker's state", () => {
    expect(workerWord({ state: "in_review", parked: true })).toEqual({ tone: "parked", word: "in review" });
    expect(workerWord({ state: "something_new", parked: false }).word).toBe("not known");
  });
});

describe("a runtime's address", () => {
  it("is under Fleet, and a bad id is the fleet", () => {
    const r = readRoute({ pathname: "/console/instance/fleet/dp_1", search: "?org=o" });
    expect(r).toEqual({ page: "instance-fleet", org: "o", runtime: "dp_1" });
    expect(routeHref(r)).toBe("/console/instance/fleet/dp_1?org=o");
    expect(readRoute({ pathname: "/console/instance/fleet/a%20b", search: "" }).runtime).toBeNull();
    expect(readRoute({ pathname: "/console/instance/alarms/dp_1", search: "" }).runtime).toBeNull();
  });
});

describe("stopping wakes on a node", () => {
  const u = { used: null, total: null, percent: null };
  const node = (n: Partial<InstanceNode>): InstanceNode => ({ name: "n1", ready: true, memory: u, cpu: u, disk: u, by_org: [], system_bytes: null, system_percent: null, runtimes: [], ...n });
  it("is offered only where runtimes wake", () => {
    expect(wakeAction(node({}))).toBeNull();
    expect(wakeAction(node({ takes_runtimes: true, taking_wakes: true, held: null }))).toBe("stop");
    expect(wakeAction(node({ takes_runtimes: true, held: { since: "", by: "Ada" } }))).toBe("allow");
  });
  it("warns when no other node would take them", () => {
    const n1 = node({ taking_wakes: true }), n2 = node({ name: "n2", taking_wakes: true }), held = node({ name: "n3", taking_wakes: false, held: { since: "", by: "" } });
    expect(onlyWakeNode(n1, [n1, n2])).toBe(false);
    expect(onlyWakeNode(n1, [n1, held])).toBe(true);
  });
});

describe("a runtime's memory", () => {
  it("offers the default, the sizes above it, and the one it has", () => {
    expect(memoryChoices({ gib: 24, default_gib: 24, max_gib: 64 })).toEqual([24, 32, 48, 64]);
    expect(memoryChoices({ gib: 40, default_gib: 3, max_gib: 60 })).toEqual([3, 16, 24, 32, 40, 48, 60]);
  });
});
