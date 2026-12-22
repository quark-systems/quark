import { describe, expect, it } from "vitest";
import type { SplitItem, SplitPreview, SplitSpec } from "./api/splits";
import { amounts, dropTeam, itemsOf, keepHere, listed, OFFICE, parseProposed, parseTransfer, reassign, renameTeam, splitRows, waits } from "./splitPlan";

const counts = { issues: 0, open_issues: 0, memories: 0, decisions: 0, open_decisions: 0, memory_proposals: 0, artifacts: 0, lfs_objects: 0 };
const issue = (id: string, target: string | undefined, more: Partial<SplitItem> = {}): SplitItem => ({ kind: "issue", id, title: id, target, ...more });
const spec: SplitSpec = { targets: [
  { name: "Engine", labels: ["engine", "api"], artifacts: ["engine-design"] },
  { name: "Lake", issues: ["t-3"] },
] };
const preview: SplitPreview = {
  targets: [{ name: "Engine", dir: "engine", counts }, { name: "Lake", dir: "lake", counts }],
  left_behind: counts,
  items: [
    issue("t-1", "engine", { labels: ["engine"] }), issue("t-2", "engine", { labels: ["engine", "ui"], closed: true }),
    issue("t-3", "lake", { in_work: true }), issue("t-4", undefined),
    { kind: "artifact", id: "art_1", title: "Engine design", target: "engine" },
    { kind: "memory", id: "port", title: "Port 7400" },
  ],
  links: [
    { target: "lake", issue: "t-3", depends_on_target: "engine", depends_on: "t-1", kind: "blocks" },
    { target: "", issue: "t-4", depends_on_target: "engine", depends_on: "t-2", kind: "blocks" },
  ],
};

describe("split plan", () => {
  it("lists the teams, then the project that keeps the rest", () => {
    expect(splitRows(spec, preview, "Tempo").map((r) => [r.key, r.name])).toEqual([["engine", "Engine"], ["lake", "Lake"], [OFFICE, "Tempo"]]);
    expect(itemsOf(preview.items, "engine").map((i) => i.id)).toEqual(["t-1", "art_1", "t-2"]);
    expect(itemsOf(preview.items, OFFICE).map((i) => i.id)).toEqual(["t-4", "port"]);
  });
  it("takes an issue out of a team that has it by label, and leaves the others there", () => {
    const next = reassign(spec, preview, preview.items[0], "lake");
    expect(next.targets[0]).toMatchObject({ labels: ["api"], issues: ["t-2"] });
    expect(next.targets[1].issues).toEqual(["t-3", "t-1"]);
    expect(spec.targets[0].labels).toEqual(["engine", "api"]);
  });
  it("keeps an item in the project, and finds an artifact the plan names by slug", () => {
    expect(reassign(spec, preview, preview.items[2], OFFICE).targets[1].issues).toEqual([]);
    const next = reassign(spec, preview, preview.items[4], "lake");
    expect(next.targets.map((t) => t.artifacts)).toEqual([[], ["art_1"]]);
    expect(next.targets[0].labels).toEqual(["engine", "api"]);
  });
  it("counts only open issues waiting for open ones", () => {
    expect(waits(preview).map((w) => [w.issue.id, w.from, w.on.id, w.to])).toEqual([["t-3", "lake", "t-1", "engine"]]);
  });
  it("reads what the coordinator proposed", () => {
    const text = `Split plan, revision 2 (last changed by coordinator). Each team takes:
- Engine: 34 issues (20 open), 11 memories, 4 library files
  Repos: engine
- Lake writes: 26 issues (9 open), 9 memories, 2 library files
  Repos: lake
This Project becomes their program office and keeps: 12 issues (3 open), 23 memories, 7 library files

In the way; it cannot be applied yet:
- t-41 has a worker on it

Worth knowing:
- secrets (2) set for this Project stay with it

Nothing has changed yet. Only the user can apply the plan.`;
    expect(parseProposed(text)).toEqual({ teams: ["Engine", "Lake writes"], issues: 60, memories: 20, files: 6, blocked: 1 });
    expect(parseProposed("This Project was split into Engine")).toBeNull();
    expect(listed(["Engine", "Lake writes", "Access"])).toBe("Engine, Lake writes and Access");
  });
});

describe("a plan to hand work over", () => {
  const item = (kind: SplitItem["kind"], id: string, more: Partial<SplitItem> = {}): SplitItem => ({ kind, id, title: id, target: "lake", ...more });
  const plan = { items: [item("issue", "t-1", { labels: ["lake"] }), item("issue", "t-2", { labels: ["lake", "docs"] }), item("issue", "t-3", { target: null }), item("decision", "d1")] } as SplitPreview;

  it("keeps one item here, writing out what its label took", () => {
    const spec = { to: "p2", labels: ["lake"], decisions: ["d1"] };
    expect(keepHere(spec, plan, plan.items[0])).toEqual({ to: "p2", labels: [], issues: ["t-2"], decisions: ["d1"] });
    expect(keepHere(spec, plan, plan.items[3])).toEqual({ to: "p2", labels: ["lake"], decisions: [] });
  });

  it("reads the coordinator's answer", () => {
    const text = "Hand over to Lake, west, revision 2 (last changed by coordinator). Lake, west takes 3 issues (2 open), 1 memories, 0 library files and a copy of 1 decisions.\n\nIn the way; it cannot be applied yet:\n- t-1 has a worker on it\n\nNothing has changed yet.";
    const p = parseTransfer(text)!;
    expect(p).toEqual({ to: "Lake, west", merge: false, issues: 3, memories: 1, files: 0, decisions: 1, blocked: 1 });
    expect(amounts(p)).toBe("3 issues, 1 memory and 1 decision");
    expect(parseTransfer("no plan")).toBeNull();
  });
});

it("renames and drops a team in the plan", () => {
  const spec: SplitSpec = { targets: [{ name: "Engine", issues: ["t-1"] }, { name: "Lake" }] };
  expect(renameTeam(spec, 1, "Lakehouse").targets).toEqual([{ name: "Engine", issues: ["t-1"] }, { name: "Lakehouse" }]);
  expect(dropTeam(spec, 0).targets).toEqual([{ name: "Lake" }]);
});
