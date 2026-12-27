import { describe, expect, it } from "vitest";
import type { Decision, MemoryProposal, PullRequest, Task } from "./api";
import { inboxItems, inboxSummary, matches } from "./agentInbox";

const NOW = Date.parse("2026-12-24T12:00:00Z");
const at = (h: number) => new Date(NOW - h * 3_600_000).toISOString();
const byId = <T extends { id: string }>(...l: T[]) => Object.fromEntries(l.map((x) => [x.id, x]));
const task = (id: string, state: Task["state"], over: Partial<Task> = {}): Task =>
  ({ id, project_id: "p1", title: `Task ${id}`, state, created_at: at(5), updated_at: at(1), ...over });
const decision = (id: string, over: Partial<Decision> = {}): Decision =>
  ({ id, project_id: "p1", question: `Q ${id}`, state: "open", opened_at: at(2), ...over }) as Decision;
const pr = (id: string, over: Partial<PullRequest>): PullRequest =>
  ({ id, project_id: "p1", repo: "a/b", number: 7, title: "Fix it", state: "open", checks_state: "passing", updated_at: at(1), ...over }) as PullRequest;
const PROMPT = "My terminal shows a prompt waiting for a keypress\n\n```\nnpm run db:reset\nAllow this command?\n```\n\nChoices:\n1. Yes\n2. No\n";

const src = (o: Partial<Parameters<typeof inboxItems>[0]>) => ({ decisions: {}, memories: {}, prs: {}, tasks: {}, ...o });

describe("inboxItems", () => {
  it("shows a waiting worker once, through its question, with a prompt read as one", () => {
    const items = inboxItems(src({
      tasks: byId(task("t1", "needs_decision"), task("t2", "blocked", { state_note: "No access" })),
      decisions: byId(decision("d1", { task_id: "t1", question: PROMPT }), decision("d2", { opened_at: at(9) }), decision("d3", { state: "answered" })),
    }), NOW);
    expect(items.map((i) => [i.key, i.lane, i.word])).toEqual([
      ["decision:d2", "needs", "Decision"], ["decision:d1", "needs", "Prompt"], ["worker:t2", "needs", "Stuck"],
    ]);
    expect(items[1]).toMatchObject({ title: "Allow this command?", detail: "Task t1 · read off its screen", taskId: "t1" });
  });

  it("does not ask you about what the coordinator is handling", () => {
    const m = { id: "m1", project_id: "p1", text: "x", state: "triage", proposed_at: at(1), source: "worker", evidence: { files: [] } } as MemoryProposal;
    const items = inboxItems(src({ tasks: byId(task("t1", "needs_decision")), memories: byId(m, { ...m, id: "m2", state: "proposed" }) }), NOW);
    expect(items.map((i) => [i.key, i.lane])).toEqual([["memory:m2", "needs"], ["worker:t1", "running"]]);
  });

  it("keeps finished work a day, and says a merged worker once", () => {
    const items = inboxItems(src({
      tasks: byId(task("t1", "done"), task("t2", "done", { updated_at: at(30) }), task("t3", "done"), task("t4", "failed", { updated_at: at(99) })),
      prs: byId(pr("a", { state: "merged", merged_at: at(3), task_id: "t1" }), pr("b", { checks_state: "failing" }), pr("c", {})),
    }), NOW);
    expect(items.map((i) => [i.key, i.word])).toEqual([["pr:b", "Check failed"], ["worker:t4", "Failed"], ["worker:t3", "Done"], ["pr:a", "Merged"]]);
  });

  it("filters, hides projects and sums up", () => {
    const s = src({ decisions: byId(decision("d1"), decision("d2", { project_id: "p2", question: PROMPT })), tasks: byId(task("t1", "running"), task("t2", "failed")) });
    const items = inboxItems(s, NOW);
    expect(items.filter((i) => matches(i, "prompt")).map((i) => i.key)).toEqual(["decision:d2"]);
    expect(items.filter((i) => matches(i, "failed")).map((i) => i.key)).toEqual(["worker:t2"]);
    expect(inboxSummary(items, 2)).toBe("2 need you · 1 running · 1 failed across 2 projects");
    expect(inboxSummary(inboxItems(s, NOW, new Set(["p1"])), 1)).toBe("1 needs you");
    expect(inboxSummary([])).toBe("Nothing needs you.");
  });
});
