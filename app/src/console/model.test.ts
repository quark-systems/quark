import { describe, expect, it } from "vitest";
import { clusterRow, hours, matches, summary, when } from "./model";
import type { CloudCluster, OrgMember } from "./api";

const now = Date.parse("2026-12-13T12:00:00Z");
const cluster = (o: Partial<CloudCluster>): CloudCluster => ({
  id: "dp_1", name: "Personal", region: "cluster", status: "active", address: null, version: "0.5.3",
  nodes: null, last_seen: "2026-12-13T11:59:40Z", created_at: "2026-12-01T00:00:00Z", created_by: "u_m", ...o,
});
const matt: OrgMember = { user: { id: "u_m", name: "Matt", login: "matt" }, role: "admin" };
const priya: OrgMember = { user: { id: "u_p", name: "Priya Shah" }, role: "member" };

describe("clusterRow", () => {
  it("reads a reporting Cluster as running, with its worker hosts", () => {
    const r = clusterRow(cluster({}), { state: "running", worker_hosts: [{ name: "w-1", state: "running" }, { name: "w-2", state: "suspended" }] }, [matt, priya], now);
    expect(r).toMatchObject({ state: "busy", stateLabel: "Running", used: "Now", owner: "Matt",
      hosts: "Coordinator host · 1 of 2 worker hosts awake" });
  });
  it("reads a suspended Cluster as asleep, last used when it last reported", () => {
    const r = clusterRow(cluster({ last_seen: "2026-12-13T11:25:00Z" }), { state: "suspended", worker_hosts: [] }, [matt], now);
    expect(r).toMatchObject({ state: "idle", stateLabel: "Asleep", filter: "asleep", used: "35 min ago" });
  });
  it("shows a runtime the full Quark Cluster can't wake as a failure, saying why", () => {
    const why = "The Quark Cluster has no room for it right now: other runtimes are awake.";
    const r = clusterRow(cluster({ last_seen: "2026-12-13T11:25:00Z" }), { state: "suspended", wake_error: why, worker_hosts: [] }, [matt], now);
    expect(r).toMatchObject({ state: "failed", stateLabel: "Can't wake", filter: "attention", problem: why });
  });
  it("flags a Cluster that neither reports nor sleeps", () => {
    const r = clusterRow(cluster({ last_seen: "2026-12-12T10:00:00Z" }), { state: null, worker_hosts: null }, [matt], now);
    expect(r).toMatchObject({ state: "failed", stateLabel: "Not reporting", filter: "attention" });
    expect(r.problem).toContain("yesterday");
  });
  it("shows starting and failed Clusters from Quark Cloud's record", () => {
    expect(clusterRow(cluster({ status: "pending", last_seen: null }), undefined, [], now)).toMatchObject({ stateLabel: "Starting" });
    expect(clusterRow(cluster({ status: "failed" }), undefined, [], now)).toMatchObject({ stateLabel: "Couldn't start", filter: "attention" });
  });
  it("shows a Cluster being deleted, with no way to open, wake or upgrade it", () => {
    expect(clusterRow(cluster({ status: "deleting" }), undefined, [], now)).toMatchObject({
      state: "queued", stateLabel: "Deleting…", filter: "attention",
      problem: "This runtime is being deleted. Quark will keep trying, and you can try again.",
    });
  });
  it("says so when the owner isn't known", () => {
    expect(clusterRow(cluster({ created_by: null }), undefined, [matt], now).owner).toBe("—");
  });
});

describe("summary and filters", () => {
  const rows = [
    clusterRow(cluster({ id: "a", name: "acme-platform" }), { state: "running", worker_hosts: [] }, [matt, priya], now),
    clusterRow(cluster({ id: "b", name: "sandbox", created_by: "u_p" }), { state: "suspended", worker_hosts: [] }, [matt, priya], now),
    clusterRow(cluster({ id: "c", status: "failed" }), undefined, [matt, priya], now),
  ];
  it("counts by state", () => expect(summary(rows)).toBe("3 runtimes · 1 running · 1 asleep · 1 needs attention"));
  it("filters by state and by name or owner", () => {
    expect(rows.filter((r) => matches(r, "asleep", ""))).toHaveLength(1);
    expect(rows.filter((r) => matches(r, "all", "priya")).map((r) => r.name)).toEqual(["sandbox"]);
  });
  it("words times like the boards", () => {
    expect(when("2026-12-10T12:00:00Z", now)).toBe("3 days ago");
    expect(when(null, now)).toBe("—");
  });
  it("can be upgraded when the Quark Cluster says it's on an older image", () => {
    const c = { id: "dp_1", name: "a", region: "cluster", status: "active", address: null, version: "0.5.0", nodes: null, last_seen: null, created_at: "2026-12-01T00:00:00Z" };
    expect(clusterRow(c, { state: "suspended", current: false, worker_hosts: [] }, []).outdated).toBe(true);
    expect(clusterRow(c, { state: "suspended", current: true, worker_hosts: [] }, []).outdated).toBe(false);
    expect(clusterRow(c, { state: "suspended", worker_hosts: [] }, []).outdated).toBe(false);
  });
});

describe("hours", () => {
  it("reads awake time the way people say it", () => {
    expect(hours(undefined)).toBe("0 h");
    expect(hours(0.01)).toBe("1 min");
    expect(hours(0.5)).toBe("30 min");
    expect(hours(3.46)).toBe("3.5 h");
    expect(hours(120.4)).toBe("120 h");
  });
});
