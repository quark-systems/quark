import { describe, expect, it } from "vitest";
import type { Account, DispatchQueue, Task } from "./api";
import { backlogBars, globalPauseControls, queueView } from "./queue";

const NOW = new Date(2026, 11, 24, 15, 0);
const at = (h: number) => new Date(2026, 11, 24, h, 0).toISOString();
const task = (id: string, t: Partial<Task>): Task =>
  ({ id, project_id: "p", title: id, state: "running", created_at: at(9), updated_at: at(9), harness: "codex", ...t });
const account = (id: string, a: Partial<Account>, left: number | null, resets?: string): Account =>
  ({ id, harness: "codex", label: id, default: false, pools: [], health: {}, active_tasks: 0, launchable: true, ...a,
    quota: { state: left == null ? "unavailable" : "known", remaining_percent: left, windows: resets ? [{ id: "w", label: "5h", percent_remaining: left, resets_at: resets }] : [] } }) as unknown as Account;

describe("queueView", () => {
  it("lists what waits oldest first, saying why and which needs an agent chosen", () => {
    const v = queueView([
      task("late", { state: "queued", created_at: at(12), state_note: "host mac is full (4 of 4 workers)" }),
      task("early", { state: "queued", created_at: at(10), state_note: "waiting for its agent to be chosen: no rule matched" }),
    ], [], NOW);
    expect(v.waiting.map((w) => [w.task.id, w.needsAgent, w.why])).toEqual([
      ["early", true, "No rule matched"], ["late", false, "Host mac is full (4 of 4 workers)"],
    ]);
  });

  it("groups running workers by account, held ones first; parked workers hold no slot", () => {
    const v = queueView([
      task("a", { account_id: "work" }), task("b", { account_id: "work", state: "needs_decision" }),
      task("c", { account_id: "work", state: "needs_decision", parked_at: at(11) }), task("d", { state: "done", updated_at: at(14) }),
      task("old", { state: "done", updated_at: new Date(2026, 11, 23, 14).toISOString() }),
    ], [account("work", {}, 60), account("spare", {}, 0, at(18)), account("off", { enabled: false }, 0)], NOW);
    expect(v.running).toBe(2);
    expect(v.spent).toBe(1);
    expect(v.tracks.map((t) => [t.key, t.held, t.slots.map((s) => s.state)])).toEqual([["spare", true, []], ["work", false, ["busy", "needs"]]]);
    expect(v.tracks[0].note).toMatch(/^Quota used up until 6:00/);
    expect(v.tracks[1].note).toBe("60% of its quota left");
    expect(v.finished.map((t) => t.id)).toEqual(["d"]);
  });

  it("sums the backlog up for the chart", () => {
    const b = backlogBars([{ at: at(9), waiting: 0 }, { at: at(10), waiting: 4 }]);
    expect(b.most).toBe(4);
    expect(b.bars.map((x) => x.n)).toEqual([0, 4]);
  });
});

describe("globalPauseControls", () => {
  it("keeps the machine limit when pausing and resuming", () => {
    const queue = (over: Partial<DispatchQueue>): DispatchQueue => ({
      paused: false,
      projects: [],
      backlog: [],
      ...over,
    });
    expect(globalPauseControls(queue({ machine_max_workers: 2 }))).toEqual({
      paused: true,
      machine_max_workers: 2,
    });
    expect(globalPauseControls(queue({ paused: true, machine_max_workers: 2 }))).toEqual({
      paused: false,
      machine_max_workers: 2,
    });
  });

  it("omits the field when the queue does not know it", () => {
    const controls = globalPauseControls({
      paused: false,
      projects: [],
      backlog: [],
    });
    expect(JSON.stringify(controls)).toBe('{"paused":true}');
  });
});
