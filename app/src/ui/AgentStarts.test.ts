import { renderToString } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { AgentGeneration } from "../api";
import { AgentStartRow, MAX_PAGES, REREAD_DELAYS_MS, STARTS_PAGE, needsMorePages, newestMatchingId, quietSingleStart, rereadForNewEntry, showableStarts } from "./AgentStarts";

const ada = { id: "per_ada", name: "Ada Lovelace", proof: "quark_cloud" };
const declared = { id: "per_local", name: null, proof: "declared" };

const entry = (over: Partial<AgentGeneration> = {}): AgentGeneration => ({
  id: "gen-1", project_id: "p1", task_id: "t1", kind: "worker", generation: "gen-1",
  cause: "spawn", started_by: { kind: "person", person: ada }, accountable: { source: "asked", person: ada },
  harness: "claude-code", model: "sonnet", started_at: "2026-12-30T10:00:00Z", ...over,
});

describe("showableStarts", () => {
  it("keeps signed-in, declared, not-known and missing entries alike", () => {
    const list = [
      entry({ id: "g1" }),
      entry({ id: "g2", started_by: { kind: "person", person: declared }, accountable: { source: "declared", person: declared } }),
      entry({ id: "g3", started_by: { kind: "coordinator" }, accountable: { source: "not_known" } }),
      entry({ id: "g4", started_by: undefined, accountable: undefined }),
      entry({ id: "g5", started_by: { kind: "unknown" }, accountable: { source: "unknown" } }),
    ];
    expect(showableStarts(list, false).map((e) => e.id)).toEqual(["g1", "g2", "g3", "g4", "g5"]);
  });
  it("keeps a mixed list in order, signed-in and plain together", () => {
    const list = [
      entry({ id: "plain", started_by: { kind: "coordinator" }, accountable: { source: "declared", person: declared } }),
      entry({ id: "signed" }),
    ];
    expect(showableStarts(list, false).map((e) => e.id)).toEqual(["plain", "signed"]);
  });
  it("coordinatorOnly keeps only coordinator entries", () => {
    const list = [entry({ id: "w", kind: "worker" }), entry({ id: "c", kind: "coordinator", task_id: null })];
    expect(showableStarts(list, true).map((e) => e.id)).toEqual(["c"]);
    expect(showableStarts(list, false).map((e) => e.id)).toEqual(["w", "c"]);
  });
  it("an unknown kind with a confirmed starter still shows", () => {
    expect(showableStarts([entry({ kind: "brand-new-kind" })], false)).toHaveLength(1);
  });
});

describe("quietSingleStart", () => {
  const plain = (over: Partial<AgentGeneration> = {}): AgentGeneration =>
    entry({ started_by: { kind: "coordinator" }, accountable: { source: "declared", person: declared }, ...over });
  it("a single first plain start, read to the end, is quiet", () => {
    expect(quietSingleStart([plain({ cause: "spawn" })], true)).toBe(true);
  });
  it("a single first plain start with a further page is not quiet", () => {
    expect(quietSingleStart([plain({ cause: "spawn" })], false)).toBe(false);
  });
  it("a single relaunch, or any other cause, shows", () => {
    for (const cause of ["relaunch", "recover", "wake", "unknown", undefined]) {
      expect(quietSingleStart([plain({ cause })], true)).toBe(false);
    }
  });
  it("two plain starts show, even when both are first starts", () => {
    expect(quietSingleStart([plain({ id: "a", cause: "spawn" }), plain({ id: "b", cause: "spawn" })], true)).toBe(false);
  });
  it("a single signed-in first start shows, as before", () => {
    expect(quietSingleStart([entry({ cause: "spawn" })], true)).toBe(false);
  });
  it("a lone first start with a person of unknown proof is not quiet", () => {
    const unknown = { id: "per_ada", name: "Ada", proof: "new-proof" };
    expect(quietSingleStart([entry({ cause: "spawn", started_by: { kind: "coordinator" }, accountable: { source: "asked", person: unknown } })], true)).toBe(false);
  });
  it("nothing visible is not the single-start case", () => {
    expect(quietSingleStart([], true)).toBe(false);
  });
});

describe("newestMatchingId", () => {
  it("a task's newest entry is the page's newest", () => {
    expect(newestMatchingId([entry({ id: "w1" }), entry({ id: "c1", kind: "coordinator", task_id: null })], false)).toBe("w1");
  });
  it("coordinatorOnly skips a newer worker start", () => {
    expect(newestMatchingId([entry({ id: "w1" }), entry({ id: "c1", kind: "coordinator", task_id: null })], true)).toBe("c1");
    expect(newestMatchingId([entry({ id: "w1" })], true)).toBeNull();
    expect(newestMatchingId([], true)).toBeNull();
  });
});

describe("needsMorePages", () => {
  it("stops at the target, when exhausted, or at the page budget", () => {
    expect(needsMorePages(STARTS_PAGE, STARTS_PAGE, false, 1)).toBe(false);
    expect(needsMorePages(3, STARTS_PAGE, false, 1)).toBe(true);
    expect(needsMorePages(3, STARTS_PAGE, true, 1)).toBe(false);
    expect(needsMorePages(3, STARTS_PAGE, false, MAX_PAGES)).toBe(false);
  });
});

describe("re-read limits", () => {
  it("at most three re-reads, with growing waits", () => {
    expect(REREAD_DELAYS_MS).toHaveLength(3);
    expect(REREAD_DELAYS_MS).toEqual([...REREAD_DELAYS_MS].sort((a, b) => a - b));
  });
  it("asks exactly once when a new entry is there at the first re-read", async () => {
    const load = vi.fn().mockResolvedValueOnce("gen-new");
    await expect(rereadForNewEntry("gen-old", load, [1, 2, 3], async () => {})).resolves.toBe(1);
    expect(load).toHaveBeenCalledTimes(1);
  });
  it("asks exactly three times when nothing new is there", async () => {
    const load = vi.fn().mockResolvedValue("gen-old");
    await expect(rereadForNewEntry("gen-old", load, [1, 2, 3], async () => {})).resolves.toBe(3);
    expect(load).toHaveBeenCalledTimes(3);
  });
  it("stops when cancelled, without asking again", async () => {
    let cancelled = false;
    const load = vi.fn().mockResolvedValue("gen-old");
    const p = rereadForNewEntry("gen-old", load, [1, 2, 3], async () => { cancelled = true; }, () => cancelled);
    await expect(p).resolves.toBe(0);
    expect(load).not.toHaveBeenCalled();
  });
});

describe("AgentStartRow", () => {
  it("shows what it is, why, who started it, who is accountable, harness and model", () => {
    const html = renderToString(AgentStartRow({ entry: entry() }));
    expect(html).toContain("Worker");
    expect(html).toContain("started");
    expect(html).toContain("Ada Lovelace");
    expect(html).toContain("asked for this task");
    expect(html).toContain("claude-code · sonnet");
    expect(html).toContain('data-testid="agent-start"');
  });
  it("never shows the generation id or a person's id", () => {
    const html = renderToString(AgentStartRow({ entry: entry({ id: "gen-secret-123", generation: "gen-secret-123" }) }));
    expect(html).not.toContain("gen-secret-123");
    expect(html).not.toContain("per_ada");
  });
  it("a coordinator's owner is the owner when this agent started, and a lower-case cause reads in words", () => {
    const html = renderToString(AgentStartRow({
      entry: entry({ kind: "coordinator", task_id: null, cause: "relaunch",
        started_by: { kind: "person", person: { id: "per_g", name: "Grace Hopper", proof: "oidc" } },
        accountable: { source: "owner", person: { id: "per_g", name: "Grace Hopper", proof: "oidc" } },
        harness: null, model: undefined }),
    }));
    expect(html).toContain("Coordinator");
    expect(html).toContain("relaunched");
    expect(html).toContain("owner when this agent started");
    expect(html).not.toContain("claude-code");
  });
  it("a declared start shows plain: when, why, agent and model, no person", () => {
    const html = renderToString(AgentStartRow({
      entry: entry({ cause: "relaunch", harness: "opencode", model: "genesis/glimmer",
        started_by: { kind: "coordinator" },
        accountable: { source: "declared", person: { id: "per_1", name: null, proof: "declared" } } }),
    }));
    expect(html).toContain("Worker");
    expect(html).toContain("relaunched");
    expect(html).toContain("opencode · genesis/glimmer");
    expect(html).not.toContain("This computer");
    expect(html).not.toContain("Accountable");
    expect(html).not.toContain("Started by");
    expect(html).not.toContain("the coordinator");
    expect(html).not.toContain("per_1");
    expect(html).not.toContain("not confirmed");
  });
  it("not-known and missing attribution show plain too", () => {
    for (const over of [
      { started_by: { kind: "coordinator" }, accountable: { source: "not_known" } },
      { started_by: undefined, accountable: undefined },
      { started_by: { kind: "unknown" }, accountable: { source: "unknown" } },
    ]) {
      const html = renderToString(AgentStartRow({ entry: entry({ cause: "wake", harness: null, model: undefined, ...over }) }));
      expect(html).toContain("Worker");
      expect(html).toContain("woken");
      expect(html).not.toContain("Accountable");
      expect(html).not.toContain("Started by");
      expect(html).not.toContain("This computer");
    }
  });
  it("a person with an unknown proof is named, with 'not known how', not confirmed", () => {
    const unknown = { id: "per_ada", name: "Ada", proof: "new-proof" };
    const html = renderToString(AgentStartRow({
      entry: entry({ cause: "spawn", started_by: { kind: "coordinator" }, accountable: { source: "asked", person: unknown } }),
    }));
    expect(html).toContain("Accountable");
    expect(html).toContain("Ada");
    expect(html).toContain("not known how the person was confirmed");
    expect(html).not.toContain("confirmed by sign-in");
    expect(html).not.toContain("This computer");
  });
  it("a mixed list keeps the signed-in row attributed and the plain row plain", () => {
    const signed = renderToString(AgentStartRow({ entry: entry() }));
    const plain = renderToString(AgentStartRow({
      entry: entry({ started_by: { kind: "coordinator" }, accountable: { source: "declared", person: declared } }),
    }));
    expect(signed).toContain("Ada Lovelace");
    expect(plain).not.toContain("Ada Lovelace");
    expect(plain).not.toContain("This computer");
  });
});
