import { describe, expect, it } from "vitest";
import { alarmNote, alarmWhen, bytes, healthLine, hostWord, lasted, matches, nodeWord, orgGroups, runtimeName, runtimeWord, sortAlarms, worst } from "./instanceModel";
import { isInstancePage, pageFor, pageHref, readRoute } from "./route";
import type { InstanceAlarm, InstanceNode } from "./api";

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
