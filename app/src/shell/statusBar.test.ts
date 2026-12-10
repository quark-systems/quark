import { describe, expect, it } from "vitest";
import { tightestAccount, workerCounts } from "./StatusBar";
import type { Account } from "../api";

const acct = (id: string, quota: Partial<Account["quota"]>, extra: Partial<Account> = {}) =>
  ({ id, harness: "claude", label: id, default: false, pools: [], active_tasks: 0, launchable: true,
    health: {} as Account["health"], quota: { state: "known", windows: [], ...quota }, ...extra }) as Account;

describe("tightestAccount", () => {
  it("picks the enabled account with the least quota left", () => {
    const got = tightestAccount([acct("a", { remaining_percent: 60 }), acct("b", { remaining_percent: 12.4 }),
      acct("c", { remaining_percent: 3 }, { enabled: false }), acct("d", { state: "pending", remaining_percent: 1 })]);
    expect(got?.account.id).toBe("b");
    expect(got?.percent).toBe(12);
  });
  it("is null with no reading", () => {
    expect(tightestAccount([acct("a", { state: "unavailable" })])).toBeNull();
  });
});

describe("workerCounts", () => {
  it("counts running and queued workers in listed projects, skipping cleared ones", () => {
    const tasks = [
      { project_id: "p", state: "running" }, { project_id: "p", state: "queued" }, { project_id: "p", state: "running", cleared_at: "x" },
      { project_id: "hidden", state: "running" }, { project_id: "p", state: "in_review" },
    ];
    expect(workerCounts(tasks, new Set(["hidden"]))).toEqual({ running: 1, queued: 1 });
  });
});
