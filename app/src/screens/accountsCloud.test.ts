import { describe, expect, it } from "vitest";
import type { Account } from "../api";
import { runtimeSignIns } from "./Accounts";

const account = (over: Partial<Account>): Account => ({
  id: "acc_1", harness: "claude-code", label: "Mine", default: false, pools: [], health: { state: "configured" },
  quota: {} as Account["quota"], active_tasks: 0, launchable: true, token: true, host_token: { hint: "bgAA", set_at: "2026-12-14T10:00:00Z" }, ...over,
});

describe("sign-ins kept in a runtime", () => {
  it("finds a working token account by agent", () => {
    expect(runtimeSignIns([account({})])).toEqual({ claude: { hint: "…bgAA" } });
    expect(runtimeSignIns([account({ harness: "kiro", token: false, api_key: true, host_token: null })])).toEqual({ kiro: { hint: null } });
  });
  it("leaves out what is off, going away, not signed in, or the harness's own login", () => {
    expect(runtimeSignIns([account({ enabled: false })])).toEqual({});
    expect(runtimeSignIns([account({ removing: true })])).toEqual({});
    expect(runtimeSignIns([account({ health: { state: "not_configured" } })])).toEqual({});
    expect(runtimeSignIns([account({ token: false, host_token: null })])).toEqual({});
  });
  it("leaves out one the person's account already signs in", () => {
    expect(runtimeSignIns([account({ source: "account" })])).toEqual({});
    expect(runtimeSignIns([account({ source: "runtime" })])).toEqual({ claude: { hint: "…bgAA" } });
  });
});
