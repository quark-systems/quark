import { describe, expect, it } from "vitest";
import type { ArchivedMemory, BeadsMemory, CurationItem, MemoryEntry, MemoryProposal, UserMemoryEntry } from "./api";
import { curationGroups, lineage, pendingProposals, prLabel, promotedCopy, river, sortEntries, topicOrder } from "./memory";

const evidence = { files: [] };
const proposal = (id: string, over: Partial<MemoryProposal> = {}): MemoryProposal => ({
  id, project_id: "p1", text: id, evidence, source: "worker", state: "proposed", proposed_at: "2026-10-02T10:00:00Z", ...over,
});
const entry = (id: string, over: Partial<MemoryEntry> = {}): MemoryEntry => ({
  id, project_id: "p1", path: `memory/${id}.md`, text: id, evidence, ...over,
});

describe("pendingProposals", () => {
  it("lists one Project's undecided proposals, oldest first", () => {
    const all = [
      proposal("b", { proposed_at: "2026-10-02T11:00:00Z" }), proposal("a"), proposal("c", { state: "rejected" }),
      proposal("d", { state: "accepted" }), proposal("e", { project_id: "p2" }),
    ];
    expect(pendingProposals(all, "p1").map((m) => m.id)).toEqual(["a", "b"]);
  });
  it("puts learnings the coordinator has not vetted after those waiting on the user", () => {
    const all = [proposal("t", { state: "triage", proposed_at: "2026-10-01T00:00:00Z" }), proposal("p"), proposal("w", { state: "withdrawn" })];
    expect(pendingProposals(all, "p1").map((m) => m.id)).toEqual(["p", "t"]);
  });
});

describe("sortEntries", () => {
  it("puts the newest entry first and undated files last", () => {
    const list = [entry("by-hand"), entry("old", { accepted_at: "2026-10-01T00:00:00Z" }), entry("new", { date: "2026-10-03T00:00:00Z" })];
    expect(sortEntries(list).map((e) => e.id)).toEqual(["new", "old", "by-hand"]);
  });
});

describe("promotedCopy", () => {
  it("matches the Project and the entry, not the file name", () => {
    const shared: UserMemoryEntry[] = [
      { id: "x", path: "/m/x.md", text: "x", evidence, project_id: "p2", entry_id: "x" },
      { id: "x-2", path: "/m/x-2.md", text: "x", evidence, project_id: "p1", entry_id: "x" },
      { id: "by-hand", path: "/m/by-hand.md", text: "note", evidence },
    ];
    expect(promotedCopy(shared, entry("x"))?.id).toBe("x-2");
    expect(promotedCopy(shared, entry("by-hand"))).toBeUndefined();
  });
});

describe("prLabel", () => {
  it("shortens forge pull request URLs", () => {
    expect(prLabel("https://github.com/quark-systems/quark/pull/2")).toBe("quark-systems/quark#2");
    expect(prLabel("https://example.com/review/7")).toBe("https://example.com/review/7");
  });
});

const kept = (key: string, topic: string | null, from: string): BeadsMemory => ({
  key, value: key, details: { kind: "fact", topic, strength: 1, valid_from: from, verified_at: null, reads: 0, last_read: null, used_in: [], replaced: [] },
});
const old = (key: string, by: string | null, from: string, topic: string | null = null): ArchivedMemory => ({
  key, value: key, kind: "fact", topic, reason: "superseded", superseded_by: by, valid_from: from, valid_to: "2026-12-20T00:00:00Z", reads: 0,
});

describe("lineage", () => {
  it("follows what was replaced back to the first, oldest first, and stops at a loop", () => {
    const archive = [old("b", "c", "2026-12-02T00:00:00Z"), old("a", "b", "2026-12-01T00:00:00Z"), old("x", "y", "2026-12-01T00:00:00Z"), old("c", "a", "2026-12-03T00:00:00Z")];
    expect(lineage(kept("c", null, "2026-12-04T00:00:00Z"), archive).map((s) => s.key)).toEqual(["a", "b", "c"]);
  });
});

describe("river", () => {
  it("counts what each day taught, archived memories too, biggest topic first", () => {
    const memories = [kept("a", "ci", "2026-12-01T09:00:00Z"), kept("b", "ci", "2026-12-03T09:00:00Z"), kept("c", null, "2026-12-03T10:00:00Z")];
    const archive = [old("d", null, "2026-12-01T12:00:00Z", "deploys")];
    expect(topicOrder(memories, archive)).toEqual(["ci", "deploys"]);
    expect(river(memories, archive)).toEqual({
      stepDays: 1, steps: ["2026-12-01", "2026-12-02", "2026-12-03"], totals: [2, 0, 2],
      bands: [{ topic: "ci", counts: [1, 0, 1] }, { topic: "deploys", counts: [1, 0, 0] }, { topic: null, counts: [0, 0, 1] }],
    });
  });
  it("steps by week over a long time, and draws nothing from one day", () => {
    const far = river([kept("a", null, "2026-09-01T00:00:00Z"), kept("b", null, "2026-12-01T00:00:00Z")], []);
    expect([far?.stepDays, far?.steps.length, far?.totals.at(-1)]).toEqual([7, 14, 1]);
    expect(river([kept("a", null, "2026-12-01T00:00:00Z")], [])).toBeNull();
  });
});

describe("curationGroups", () => {
  it("groups what is undecided by kind of change", () => {
    const item = (id: string, action: CurationItem["action"], state: CurationItem["state"] = "proposed"): CurationItem =>
      ({ id, action, keys: [id], keep: null, text: null, why: "", state, created_at: "", decided_at: null, decided_by: null });
    const groups = curationGroups([item("1", "expire"), item("2", "merge"), item("3", "expire"), item("4", "charter", "accepted")]);
    expect(groups.map((g) => [g.action, g.items.map((i) => i.id)])).toEqual([["merge", ["2"]], ["expire", ["1", "3"]]]);
  });
});
