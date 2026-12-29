import { describe, expect, it } from "vitest";
import { alarmNote, alarmWhen, bytes, canRemoveAnyway, checks, checksLine, deletingNote, events, healthLine, holds, hostWord, lasted, matches, metricsNote, nodeWord, orgGroups, runtimeName, runtimeWord, sortAlarms, troubled, worst } from "./instanceModel";
import { isInstancePage, pageFor, pageHref, readRoute } from "./route";
import type { InstanceAlarm, InstanceFleet, InstanceNode } from "./api";
import { RULES } from "./SignIn";

const NOW = Date.parse("2026-12-18T10:00:00Z");
const alarm = (a: Partial<InstanceAlarm>): InstanceAlarm => ({ id: "x", state: "busy", title: "t", place: "", note: "", ...a });
const use = (percent: number | null) => ({ used: null, total: null, percent });
const node = (n: Partial<InstanceNode>): InstanceNode => ({
  name: "n1", ready: true, memory: use(40), cpu: use(20), disk: use(10), by_org: [], system_bytes: null, system_percent: null, runtimes: [], ...n,
});

describe("instance routes", () => {
  it("reads and writes the instance pages under /console/instance", () => {
    expect(readRoute({ pathname: "/console/instance", search: "" }).page).toBe("instance");
    expect(readRoute({ pathname: "/console/instance/fleet", search: "?org=o" })).toEqual({ page: "instance-fleet", org: "o", runtime: null });
    expect(readRoute({ pathname: "/console/instance/alarms", search: "" }).page).toBe("instance-alarms");
    expect(readRoute({ pathname: "/console/instance/nonsense", search: "" }).page).toBe("instance");
    expect(pageHref("instance", "o")).toBe("/console/instance?org=o");
    expect(pageHref("instance-access", null)).toBe("/console/instance/access");
    expect(isInstancePage("instance-fleet")).toBe(true);
    expect(isInstancePage("usage")).toBe(false);
  });
  it("keeps them from everyone but deployment admins", () => {
    expect(pageFor("instance", true, false)).toBe("home");
    expect(pageFor("instance-alarms", true, true)).toBe("instance-alarms");
  });
});

describe("instance words", () => {
  it("writes sizes and durations", () => {
    expect(bytes(null)).toBe("—");
    expect(bytes(384 * 1024 ** 3)).toBe("384 GiB");
    expect(bytes(1.9 * 1024 ** 4)).toBe("1.9 TiB");
    expect(lasted("2026-12-18T09:35:00Z", NOW)).toBe("25m");
    expect(lasted("2026-12-18T06:55:00Z", NOW)).toBe("3h 5m");
    expect(lasted("2026-12-16T06:00:00Z", NOW)).toBe("2d 4h");
    expect(lasted(null, NOW)).toBe("");
  });
  it("says how the instance is in one line", () => {
    expect(healthLine({ needs: 0, busy: 0, warn: 0, done: 3 })).toBe("Everything is healthy.");
    expect(healthLine({ needs: 1, busy: 2, warn: 0, done: 0 })).toBe("1 problem needs you. 2 repairs are running by themselves. Everything else is healthy.");
    expect(worst({ needs: 0, busy: 1, warn: 4, done: 0 })).toBe("busy");
    expect(worst(null)).toBe("ok");
  });
  it("says who was told and when a repair comes to the admin", () => {
    const a = alarm({ note: "Quark keeps trying.", told: "owner", escalates_at: "2026-12-18T10:15:00Z", since: "2026-12-18T09:50:00Z" });
    expect(alarmNote(a, NOW)).toMatch(/^Quark keeps trying\. The runtime's owner was told first\. Comes to you if not done by .+\.$/);
    expect(alarmWhen(a, NOW)).toBe("for 10m");
    expect(alarmNote(alarm({ state: "needs", note: "n", escalates_at: null }), NOW)).toBe("n");
  });
  it("puts what needs the admin first", () => {
    const got = sortAlarms([alarm({ id: "w", state: "warn" }), alarm({ id: "b2", since: "2" }), alarm({ id: "n", state: "needs" }), alarm({ id: "b1", since: "1" })]);
    expect(got.map((a) => a.id)).toEqual(["n", "b1", "b2", "w"]);
  });
  it("names runtimes, hosts and nodes in words", () => {
    const owner = { id: "u", name: "Dana Okafor", login: "dokafor", avatar_url: null };
    expect(runtimeName({ id: "dp_1", owner })).toBe("Dana Okafor");
    expect(runtimeName({ id: "dp_1", owner: null })).toBe("dp_1");
    expect(runtimeWord({ status: "active", state: "running", wake_error: null }).word).toBe("Awake");
    expect(runtimeWord({ status: "active", state: "suspended", wake_error: "no room" }).word).toBe("Can't wake");
    expect(runtimeWord({ status: "pending", state: null, wake_error: null }).word).toBe("Starting");
    expect(runtimeWord({ status: "deleting", state: null, wake_error: null })).toEqual({ state: "queued", word: "Deleting" });
    expect(runtimeWord({ status: "deleting", state: "running", wake_error: "no room" }).word).toBe("Deleting");
    expect(deletingNote({ delete_attempts: 0, last_delete_attempt_at: "2026-12-18T09:59:00Z" }, NOW)).not.toMatch(/failed/i);
    expect(deletingNote({ delete_attempts: 1, last_delete_attempt_at: "2026-12-18T09:35:00Z" }, NOW)).toContain("Last try was 25 min ago");
    expect(canRemoveAnyway({ status: "deleting", delete_attempts: 0 })).toBe(false);
    expect(canRemoveAnyway({ status: "deleting", delete_attempts: 1 })).toBe(true);
    expect(canRemoveAnyway({ status: "active", delete_attempts: 1 })).toBe(false);
    expect(hostWord("failed")).toEqual({ state: "failed", word: "Down" });
    expect(nodeWord(node({ ready: false })).word).toBe("Not ready");
    expect(nodeWord(node({ memory: use(93) })).word).toBe("Memory pressure");
    expect(nodeWord(node({})).word).toBe("Ready");
  });
  it("gives each org one colour and finds rows by name", () => {
    const g = orgGroups([{ id: "a" }, { id: "b" }]);
    expect([g.get("a"), g.get("b"), g.get("other")]).toEqual([0, 1, 5]);
    expect(matches("dan", "Acme", "Dana Okafor")).toBe(true);
    expect(matches("zz", "Acme", null)).toBe(false);
    expect(matches("  ", "x")).toBe(true);
  });
});

describe("checks and recent events", () => {
  const fleet = (f: Partial<InstanceFleet> = {}): InstanceFleet => ({
    host: "h", at: "2026-12-18T10:00:00Z", metrics: { ok: true, problem: null, problems: [] }, cluster_reachable: true,
    totals: { orgs: 1, people: 1, runtimes: 2, runtimes_awake: 1, projects: 1, worker_hosts: 0, worker_hosts_awake: 0, nodes: 3, nodes_ready: 3,
      memory: null, cpu: null, disk: null, workers: null, unschedulable: 0 },
    orgs: [{ id: "o", name: "O", slug: "o", people: 1, created_at: "", memory_bytes: 0, runtimes: [
      { version: "2026.12.18.4" }, { version: "2026.12.18.4" }, { version: "2026.12.17.1" },
    ].map((r, i) => ({ id: `r${i}`, status: "active", delete_attempts: 0, last_delete_attempt_at: null, state: "running", owner: null, last_seen: null, wake_error: null, wake_error_since: null,
      memory_bytes: null, nodes: [], worker_hosts: null, projects: [], ...r })) }],
    nodes: [], alarms: [], repaired: [], alarm_counts: { needs: 0, busy: 0, warn: 0, done: 0 }, thresholds: { warn: 80, crit: 90 }, ...f,
  });
  it("passes when everything answers, and says how many runtimes run the commonest release", () => {
    const c = checks(fleet());
    expect(checksLine(c)).toBe(`${c.length} of ${c.length} pass`);
    expect(c.find((x) => x.name === "Releases")?.detail).toBe("2 of 3 runtimes on 2026.12.18.4; the rest move as they wake");
  });
  it("counts a deletion that has failed once as troubled, and a first try as not", () => {
    const f = fleet();
    const deleting = (id: string, attempts: number) => ({ id, status: "deleting", delete_attempts: attempts, last_delete_attempt_at: "2026-12-18T09:35:00Z", state: null, owner: null, last_seen: null, wake_error: null, wake_error_since: null, memory_bytes: null, nodes: [], worker_hosts: null, projects: [] });
    f.orgs[0].runtimes.push(deleting("d0", 0) as never, deleting("d1", 1) as never);
    const t = troubled(f);
    expect(t.runtimes.has("d1")).toBe(true);
    expect(t.runtimes.has("d0")).toBe(false);
    expect(holds(node({ runtimes: ["d1", "r0"] }), f)).toBe("2 runtimes");
  });
  it("flags a silent gateway, nodes not ready, work waiting for room and missing metrics", () => {
    const f = fleet({ cluster_reachable: false, metrics: { ok: false, problem: "Prometheus timed out", problems: [] } });
    f.totals = { ...f.totals, nodes_ready: 2, unschedulable: 4 };
    const c = checks(f);
    expect(c.filter((x) => x.state !== "done").map((x) => x.name)).toEqual(["Gateway", "Nodes", "Room to start", "Metrics"]);
    expect(c.find((x) => x.name === "Metrics")?.detail).toBe("Prometheus timed out");
    expect(checksLine(c)).toBe("2 of 6 pass");
  });
  it("says monitoring isn't set up as a quiet check that doesn't count", () => {
    const f = fleet({ metrics: { ok: false, problem: "Prometheus is not set up (PROMETHEUS_URL)", problems: [], set_up: false } });
    const c = checks(f);
    expect(c.find((x) => x.name === "Metrics")).toMatchObject({ state: "idle", word: "Not set up" });
    expect(checksLine(c)).toBe(`${c.length - 1} of ${c.length - 1} pass`);
    expect(metricsNote(f)).toMatch(/isn't set up/);
  });
  it("lists alarms opening and clearing, newest first", () => {
    const e = events(fleet({
      alarms: [alarm({ id: "a", state: "needs", title: "Quota", place: "us-west-2", since: "2026-12-18T09:00:00Z" })],
      repaired: [alarm({ id: "b", state: "done", title: "Host crashed", place: "Acme", cleared_at: "2026-12-18T09:30:00Z" })],
    }));
    expect(e.map((x) => [x.text, x.tone])).toEqual([["Repaired: Host crashed", "ready"], ["Quota", "needs-you"]]);
  });
});

describe("access rule", () => {
  it("offers both rules, and switching to open asks first", () => {
    expect(RULES.map((r) => r.value)).toEqual(["allowlist", "open"]);
    expect(RULES[1].description).toMatch(/confirm/);
  });
});
