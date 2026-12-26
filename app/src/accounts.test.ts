import { describe, expect, it } from "vitest";
import { ownerText, waysFor } from "./accounts";
import { addable, availabilityMeta, dispositionText, placeText, proposedDispositions, usageText, groupByHarness, loginHint, parsePools, poolsFor, POOL_RE, quotaCls, quotaText, whereText } from "./accounts";
import type { Account, AccountQuota, AccountReference, HarnessInfo } from "./api";

const quota = (over: Partial<AccountQuota> = {}): AccountQuota => ({ state: "known", remaining_percent: 62.4, windows: [], ...over });
const account = (id: string, harness: string, pools: string[] = []): Account => ({
  id, harness, label: id, config_dir: `/a/${id}`, default: id.startsWith("default-"), pools,
  health: { state: "configured" }, quota: quota(), active_tasks: 0, launchable: true,
});
const harness = (id: string, name: string, account_env: string | null): HarnessInfo => ({
  id, name, roles: ["worker"], install: { installed: true, install_hint: "" }, models: { selection: "free_form" },
  efforts: [], auth: { state: "configured" }, transcript: true, account_env,
});

describe("quota labels", () => {
  it("says how much of a counted allowance is used, and any overage", () => {
    const w = { id: "monthly", label: "month", used: 435.5, limit: 1500, unit: "Bobcoins" };
    expect(usageText(w)).toBe("435.5 of 1,500 Bobcoins used");
    expect(usageText({ ...w, used: 1100, limit: 1000, unit: "credits", overage: 100 })).toBe("1,100 of 1,000 credits used, 100 over (overage)");
    expect(usageText({ id: "weekly", label: "week", percent_remaining: 40 })).toBe("");
  });

  it("says how much is left, or why there is no number", () => {
    expect(quotaText(quota())).toBe("62% left");
    expect(quotaText(quota({ state: "pending", remaining_percent: null }))).toBe("Reading quota…");
    expect(quotaText(quota({ state: "error", remaining_percent: null }))).toBe("Quota read failed");
    expect(quotaText(quota({ state: "unsupported", remaining_percent: null }))).toBe("Quota not tracked");
    const login = { provider: "claude", label: "Claude", state: "known" as const, remaining_percent: 40, windows: [] };
    expect(quotaText(quota({ remaining_percent: null, providers: [login, { ...login, provider: "kimi" }] }))).toBe("2 providers");
  });
  it("colours plenty, low and out", () => {
    expect(quotaCls(quota())).toBe("green");
    expect(quotaCls(quota({ remaining_percent: 10 }))).toBe("yellow");
    expect(quotaCls(quota({ remaining_percent: 0 }))).toBe("red");
    expect(quotaCls(quota({ state: "pending", remaining_percent: null }))).toBe("");
  });
});

describe("accounts", () => {
  it("groups by harness in the daemon's order with display names", () => {
    const g = groupByHarness(
      [account("default-claude-code", "claude-code"), account("default-codex", "codex"), account("acc_2", "claude-code")],
      [harness("claude-code", "Claude Code", "CLAUDE_CONFIG_DIR")],
    );
    expect(g.map((x) => [x.name, x.accounts.map((a) => a.id)])).toEqual([
      ["Claude Code", ["default-claude-code", "acc_2"]],
      ["codex", ["default-codex"]],
    ]);
  });
  it("parses and lists pools", () => {
    expect(parsePools(" Max, batch max ")).toEqual(["max", "batch"]);
    expect(POOL_RE.test("max-2")).toBe(true);
    expect(POOL_RE.test("-max")).toBe(false);
    expect(poolsFor([account("a", "claude-code", ["max"]), account("b", "claude-code", ["batch", "max"]), account("c", "codex", ["x"])], "claude-code"))
      .toEqual(["batch", "max"]);
  });
  it("shows how to log in under a new directory", () => {
    expect(loginHint(harness("claude-code", "Claude Code", "CLAUDE_CONFIG_DIR"), "/a/work")).toBe("CLAUDE_CONFIG_DIR=/a/work claude");
    expect(loginHint(harness("codex", "Codex", "CODEX_HOME"), "")).toBe("CODEX_HOME=<dir> codex");
    expect(loginHint(harness("gemini", "Gemini CLI", null), "/x")).toBeNull();
  });
});

describe("single-account and key harnesses", () => {
  it("offers harnesses with directories or API keys for more accounts", () => {
    const bob = { ...harness("bob", "IBM Bob", null), key_env: "BOB_API_KEY" };
    const kiro = harness("kiro", "Kiro CLI", null);
    expect(addable([harness("claude-code", "Claude Code", "CLAUDE_CONFIG_DIR"), bob, kiro]).map((h) => h.id))
      .toEqual(["claude-code", "bob"]);
  });
  it("offers each agent the ways it signs in here, less what the org leaves out", () => {
    const claude = { ...harness("claude-code", "Claude Code", "CLAUDE_CONFIG_DIR"), host_token_command: "claude setup-token" };
    const bob = { ...harness("bob", "IBM Bob", null), key_env: "BOB_API_KEY" };
    const codex = harness("codex", "Codex", null);
    const here = { cloud: false, keychain: true, policies: [] };
    const cluster = { ...here, cloud: true };
    expect(waysFor(claude, here)).toEqual(["subscription"]);
    expect(waysFor(bob, here)).toEqual(["api_key"]);
    expect(waysFor(codex, cluster)).toEqual([]);
    // On a Cluster a directory is no way in, a token is.
    expect(waysFor({ ...claude, host_token_command: null }, cluster)).toEqual([]);
    expect(waysFor(claude, cluster)).toEqual(["subscription"]);
    // Keys need somewhere to keep them.
    expect(waysFor(bob, { ...cluster, keychain: false })).toEqual([]);
    // The org's choices.
    const policies = [
      { harness: "claude-code", allowed: true, subscription: false, api_key: true },
      { harness: "bob", allowed: false, subscription: true, api_key: true },
    ];
    expect(waysFor(claude, { ...cluster, policies })).toEqual([]);
    expect(waysFor(bob, { ...cluster, policies })).toEqual([]);
    expect(waysFor(bob, { ...cluster, policies: [{ ...policies[1], allowed: true, api_key: true }] })).toEqual(["api_key"]);
  });
  it("says whose sign-in an account is", () => {
    expect(ownerText({ owner: { user_id: "usr_1", name: "ada" } })).toBe("ada's own sign-in: only ada's Projects run under it");
    expect(ownerText({ owner: null })).toBeNull();
  });
  it("says where each login is", () => {
    expect(whereText({ ...account("acc_1", "bob"), config_dir: null, api_key: true, team_id: "t-7" }))
      .toBe("API key in your Keychain, team t-7");
    expect(whereText({ ...account("acc_1", "bob"), config_dir: null, api_key: true, key_kept_in: "file" }))
      .toBe("API key in a sealed file on Quark's machine");
    expect(whereText({ ...account("default-kiro", "kiro"), config_dir: null })).toBe("the harness's own login");
    expect(whereText(account("acc_2", "claude-code"))).toBe("/a/acc_2");
    expect(whereText({ ...account("acc_3", "claude-code"), config_dir: null, token: true, host_token: { hint: "9876", set_at: "2026-12-10T00:00:00Z" } }))
      .toBe("signs in with its kept token …9876");
  });
});

describe("enabling and disabling accounts", () => {
  it("says where a disabled account stands", () => {
    expect(availabilityMeta(account("acc_a", "claude-code"))).toBeNull();
    expect(availabilityMeta({ ...account("acc_a", "claude-code"), enabled: false, availability: "draining", active_tasks: 2 })?.label)
      .toBe("Draining · 2 running");
    expect(availabilityMeta({ ...account("acc_a", "claude-code"), enabled: false, availability: "disabled" })?.label).toBe("Disabled");
    expect(availabilityMeta({ ...account("acc_a", "claude-code"), enabled: false, removing: true, active_tasks: 1 })?.label).toBe("Removing");
  });
  it("words each choice for a profile and starts from Quark's proposal", () => {
    const ref: AccountReference = {
      id: "prj_1/rules/0/0", project_id: "prj_1", project_name: "Selah", place: "rule", rule: "hard",
      harness: "claude-code", pool: "max", remaining: [], stranded: true,
      options: [{ kind: "use_pool", pool: "team", accounts: ["Work"] }, { kind: "drop" }, { kind: "keep" }],
    };
    expect(dispositionText(ref.options[0], ref)).toBe("Use pool team (Work)");
    expect(dispositionText({ kind: "use_default" }, ref)).toBe("Use claude-code's default account");
    expect(dispositionText({ kind: "drop" }, ref)).toBe("Take it out of the rule");
    expect(placeText(ref)).toBe("Rule hard");
    expect(placeText({ place: "coordinator" })).toBe("Coordinator");
    const kept = { ...ref, id: "prj_1/default/0", stranded: false, options: [] };
    expect(proposedDispositions([ref, kept])).toEqual({ "prj_1/rules/0/0": ref.options[0] });
  });
});
