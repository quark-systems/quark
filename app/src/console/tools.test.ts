import { describe, expect, it } from "vitest";
import { PROJECT_AGENTS, policyFor } from "./Tools";

describe("Tools", () => {
  it("lists only agents that can sign in in a project", () => {
    expect(PROJECT_AGENTS.map((a) => a.harness).sort()).toEqual(["bob", "claude-code", "kiro"]);
  });
  it("allows an agent either way when the org set nothing", () => {
    expect(policyFor([], "bob")).toEqual({ harness: "bob", allowed: true, subscription: true, api_key: true });
  });
});
