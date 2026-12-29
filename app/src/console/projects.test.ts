import { describe, expect, it } from "vitest";
import { lastActive } from "./kit";
import type { ClusterRow } from "./model";
import { projectState } from "./Projects";

const rt = (over: Partial<ClusterRow>): ClusterRow => ({ id: "dp_1", name: "rt", state: "busy", stateLabel: "Running", filter: "running", owner: "Leo Marsh", hosts: "", used: "", version: "", outdated: false, ...over });

describe("a project's state", () => {
  it("puts what stops it from running first", () => {
    expect(projectState({ status: "ready", activity: "working" }, rt({ state: "failed", stateLabel: "Can't wake", filter: "attention", problem: "No room." })))
      .toEqual({ state: "failed", label: "Can't wake", attention: true, problem: "No room." });
  });
  it("says asleep before what it was doing", () => {
    expect(projectState({ status: "ready", activity: "idle" }, rt({ state: "idle", stateLabel: "Asleep", filter: "asleep" })).label).toBe("Asleep");
  });
  it("uses what Quark Cloud says it is doing", () => {
    expect(projectState({ status: "ready", activity: "working" }, rt({}))).toMatchObject({ state: "busy", label: "Working", attention: false });
    expect(projectState({ status: "ready", activity: "needs_you" }, rt({}))).toMatchObject({ state: "needs", label: "Needs you", attention: true });
    expect(projectState({ status: "ready", activity: "idle" }, rt({})).label).toBe("Idle");
  });
  it("is calm while its runtime is being deleted, not an error", () => {
    expect(projectState({ status: "ready", activity: "working" }, rt({ state: "queued", stateLabel: "Deleting", filter: "attention", problem: "Being deleted.", deleting: true })))
      .toEqual({ state: "queued", label: "Deleting", attention: false, problem: "Being deleted.", deleting: true });
  });
  it("falls back to whether it is running", () => {
    expect(projectState({ status: "ready" }, rt({})).label).toBe("Running");
    expect(projectState({ status: "cloning" }, rt({})).label).toBe("Cloning");
    expect(projectState({ status: "ready" }, undefined).label).toBe("Unknown");
  });
});

describe("lastActive", () => {
  const now = new Date(2026, 11, 14, 15, 0).getTime();
  it("reads as people say it", () => {
    expect(lastActive(new Date(now - 20_000).toISOString(), now)).toBe("Just now");
    expect(lastActive(new Date(now - 12 * 60_000).toISOString(), now)).toBe("12 min ago");
    expect(lastActive(new Date(2026, 11, 14, 9, 40).toISOString(), now)).toMatch(/^Today, 9:40/);
    expect(lastActive(new Date(2026, 11, 11, 9, 40).toISOString(), now)).toMatch(/11/);
    expect(lastActive(null, now)).toBe("—");
  });
});

describe("a project whose owner left", () => {
  it("is kept, whatever its runtime last said", () => {
    expect(projectState({ status: "ready", activity: "working", kept_until: "2027-01-14T00:00:00Z" }, rt({}))).toEqual({ state: "idle", label: "Kept", attention: false });
  });
});
