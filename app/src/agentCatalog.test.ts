import { describe, expect, it } from "vitest";
import type { Account, HarnessInfo } from "./api";
import { connectChoices } from "./agentCatalog";

const harness = (id: string, extra: Partial<HarnessInfo> = {}): HarnessInfo => ({
  id, name: id, roles: ["worker"], install: { installed: true, install_hint: "" }, models: { selection: "free_form" },
  efforts: [], auth: { state: "configured" }, transcript: true, account_env: null, ...extra,
});
const account = (id: string, harness: string): Account => ({
  id, harness, label: id, default: id.startsWith("default-"), pools: [],
  health: { state: "configured" }, quota: { state: "pending", windows: [] }, active_tasks: 0, launchable: true,
});

describe("Connect an agent", () => {
  const harnesses = [
    harness("claude-code", { name: "Claude Code", account_env: "CLAUDE_CONFIG_DIR", host_token_command: "claude setup-token" }),
    harness("bob", { name: "IBM Bob", key_env: "BOB_API_KEY" }),
    harness("kiro", { name: "Kiro", key_env: "KIRO_API_KEY", install: { installed: false, install_hint: "" } }),
    harness("codex", { name: "Codex" }),
  ];
  const o = { keychain: true, org: "Acme" };

  it("groups agents by what someone can do with them on this Cluster", () => {
    const policies = [
      { harness: "bob", allowed: true, subscription: true, api_key: true },
      { harness: "codex", allowed: false, subscription: false, api_key: false },
    ];
    const c = connectChoices(harnesses, policies, [account("acc_1", "claude-code"), account("default-bob", "bob")], o);
    expect(c.ready.map((a) => a.harness)).toEqual(["claude-code", "bob"]);
    expect(c.ready[0].accounts).toBe(1);
    expect(c.ready[1].accounts).toBe(0);
    const claude = c.ready[0].ways;
    expect(claude.map((w) => [w.label, w.usable])).toEqual([["Claude subscription", true], ["Anthropic API key", false]]);
    expect(claude[1].why).toBe("Not on a Cluster yet");
    expect(c.notAllowed.map((a) => a.harness)).toEqual(["codex"]);
    // Kiro isn't installed; Gemini and the rest have no harness here at all.
    expect(c.unavailable.find((a) => a.harness === "kiro")?.reason).toBe("Not installed on this Cluster");
  });

  it("names what the org turned off", () => {
    const policies = [{ harness: "claude-code", allowed: true, subscription: false, api_key: true }];
    const c = connectChoices(harnesses, policies, [], o);
    const claude = c.unavailable.find((a) => a.harness === "claude-code")!;
    expect(claude.reason).toBe("Can't sign in on a Cluster yet");
    expect(claude.ways[0].why).toBe("Subscriptions turned off by Acme");
  });
});
