import { describe, expect, it } from "vitest";
import { adminNeeds, adminSteps, memberSteps, possessive, setupDone } from "./homeSteps";
import type { ClusterRow } from "./model";

const none = { github: null, agentsChosen: false, agentsOn: 0, myAgent: false, invited: false };

describe("an admin's setup", () => {
  it("starts on GitHub and holds later steps back", () => {
    const s = adminSteps("Acme", true, none);
    expect(s.map((x) => x.state)).toEqual(["done", "current", "todo", "todo", "todo"]);
    expect(s[0].detail).toBe("Acme · you are the owner");
    expect(setupDone(s)).toBe(false);
  });
  it("moves on as each step is done, and never waits for the optional one", () => {
    const s = adminSteps("Acme", false, { ...none, github: "acme", agentsChosen: true, agentsOn: 2 });
    expect(s.map((x) => x.state)).toEqual(["done", "done", "done", "current", "todo"]);
    expect(s[1].detail).toBe("acme on GitHub");
    expect(s[2].detail).toBe("2 agents on");
    const done = adminSteps("Acme", false, { ...none, github: "acme", agentsChosen: true, agentsOn: 1, myAgent: true });
    expect(done[4].state).toBe("todo");
    expect(setupDone(done)).toBe(true);
  });
  it("does not count agents as allowed when every one is off", () => {
    expect(adminSteps("Acme", true, { ...none, github: "acme", agentsChosen: true, agentsOn: 0 })[2].state).toBe("current");
  });
});

describe("a member's first visit", () => {
  it("asks for an agent, then a project", () => {
    expect(memberSteps("Acme", { myAgent: false, projects: 0 }).map((x) => x.state)).toEqual(["done", "current", "todo"]);
    expect(memberSteps("Acme", { myAgent: true, projects: 0 }).map((x) => x.state)).toEqual(["done", "done", "current"]);
    expect(setupDone(memberSteps("Acme", { myAgent: true, projects: 1 }))).toBe(true);
  });
});

describe("what needs an admin", () => {
  const row = (over: Partial<ClusterRow>): ClusterRow => ({ id: "dp_1", name: "rt", state: "busy", stateLabel: "Running", filter: "running", owner: "Leo Marsh", hosts: "", used: "", version: "", outdated: false, ...over });
  const now = Date.parse("2026-12-14T12:00:00Z");
  it("names the runtime's owner and the reason", () => {
    const needs = adminNeeds([row({}), row({ id: "dp_2", state: "failed", stateLabel: "Can't wake", filter: "attention", problem: "No room on the cluster." })], [], now);
    expect(needs).toHaveLength(1);
    expect(needs[0]).toMatchObject({ title: "Leo Marsh's runtime can't wake.", reason: "No room on the cluster.", runtime: "dp_2", page: "usage" });
  });
  it("counts invitations that lapse within two days", () => {
    const inv = (login: string | null, at: string) => ({ id: login ?? "x", role: "member" as const, login, invited_by: { id: "u", name: "D" }, expires_at: at });
    const needs = adminNeeds([], [inv("jo", "2026-12-15T09:00:00Z"), inv("late", "2026-12-20T09:00:00Z"), inv("gone", "2026-12-13T09:00:00Z")], now);
    expect(needs).toHaveLength(1);
    expect(needs[0].title).toBe("1 invitation expires soon.");
    expect(needs[0].reason).toBe("@jo has not joined yet.");
  });
  it("is empty when nothing is wrong", () => { expect(adminNeeds([row({})], [], now)).toEqual([]); });
});

describe("possessive", () => {
  it("handles a name that ends in s", () => {
    expect(possessive("Leo Marsh")).toBe("Leo Marsh's");
    expect(possessive("Chris")).toBe("Chris'");
  });
});
