import { describe, expect, it } from "vitest";
import { PROJECT_AGENTS, policyFor } from "./Agents";

describe("Agents", () => {
  it("lists only agents that can sign in in a project", () => {
    expect(PROJECT_AGENTS.map((a) => a.harness).sort()).toEqual(["bob", "claude-code", "codex", "kiro"]);
  });
  it("allows an agent either way when the org set nothing", () => {
    expect(policyFor([], "bob")).toEqual({ harness: "bob", allowed: true, subscription: true, api_key: true });
  });
});

describe("agreements", () => {
  it("names IBM Bob's license, the one agreement an admin accepts for the org", async () => {
    const { AGENT_CONSENTS } = await import("./Agents");
    expect(AGENT_CONSENTS.map((c) => `${c.harness}/${c.consent}`)).toEqual(["bob/license"]);
  });
});

describe("who is connected", () => {
  it("says how many of the org connected an agent", async () => {
    const { connectedLine } = await import("./Agents");
    expect(connectedLine(4, 5)).toBe("4 of 5 people connected");
    expect(connectedLine(1, 1)).toBe("1 of 1 person connected");
    expect(connectedLine(1, null)).toBe("1 person connected");
    expect(connectedLine(3, null)).toBe("3 people connected");
  });
  it("names the people a change affects, and counts the rest", async () => {
    const { nameList } = await import("./Agents");
    expect(nameList(["Sam Rivera"])).toBe("Sam Rivera");
    expect(nameList(["Sam Rivera", "Leo Marsh"])).toBe("Sam Rivera and Leo Marsh");
    expect(nameList(["A", "B", "C"])).toBe("A, B and C");
    expect(nameList(["A", "B", "C", "D", "E"])).toBe("A, B and 3 more");
  });
});

describe("connections folded into policies", () => {
  it("leaves policies alone when Quark Cloud reports none", async () => {
    const { withConnections } = await import("./api");
    const p = [{ harness: "bob", allowed: false, subscription: true, api_key: true }];
    expect(withConnections(p, undefined)).toBe(p);
  });
  it("counts 0 for an agent with no key, and adds the default policy for one the org never set", async () => {
    const { withConnections } = await import("./api");
    const out = withConnections([{ harness: "bob", allowed: false, subscription: true, api_key: true }], { "claude-code": { connected: 2 } });
    expect(out).toEqual([
      { harness: "bob", allowed: false, subscription: true, api_key: true, connected: 0, people: undefined },
      { harness: "claude-code", allowed: true, subscription: true, api_key: true, connected: 2, people: undefined },
    ]);
  });
});
