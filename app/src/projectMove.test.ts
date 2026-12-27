import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "./api";
import type { Connection } from "./connections";
import { movedAsSplit, moveTargets, targetOf, unfinished } from "./projectMove";

const conn = (over: Partial<Connection>): Connection => ({
  id: "x", kind: "cloud", name: "Team", address: "https://cloud.example/dp/dp_1", control: "https://cloud.example",
  cluster: "dp_1", last_used: "", ...over,
});

afterEach(() => vi.unstubAllGlobals());

describe("moving a project", () => {
  it("reads a move that took long: spaces first, then the report or the error", async () => {
    const answer = (body: string) => vi.stubGlobal("fetch", vi.fn(async () =>
      new Response(body, { status: 200, headers: { "content-type": "application/json" } })));
    answer(`    ${JSON.stringify({ import: { targets: [] } })}`);
    expect(await api.moveProject("p", "u", "t")).toEqual({ import: { targets: [] } });
    answer(`    ${JSON.stringify({ error: { code: "bad_gateway", message: "the Cluster refused the import" } })}`);
    await expect(api.moveProject("p", "u", "t")).rejects.toThrow("the Cluster refused the import");
  });

  it("offers only signed-in Clusters, latest first", () => {
    const list = [
      conn({ id: "a", last_used: "2026-12-01" }),
      conn({ id: "local", kind: "local", address: "http://127.0.0.1:7380", control: undefined, cluster: undefined }),
      conn({ id: "b", last_used: "2026-12-18" }),
    ];
    expect(moveTargets(list).map((c) => c.id)).toEqual(["b", "a"]);
  });

  it("finds where a move went by address", () => {
    const list = [conn({ id: "a", address: "https://cloud.example/dp/dp_1/" }), conn({ id: "b", address: "https://cloud.example/dp/dp_2" })];
    const m = { project_id: "p", moved_to: "https://cloud.example/dp/dp_2", moved_at: "", generation: 1 };
    expect(targetOf(m, list)?.id).toBe("b");
    expect(targetOf({ ...m, moved_to: "https://cloud.example/dp/dp_1" }, list)?.id).toBe("a");
    expect(targetOf({ ...m, moved_to: "https://elsewhere" }, list)).toBeNull();
  });

  it("says why a move did not finish", () => {
    expect(unfinished({ import: { targets: [{ outcome: "imported" }] }, moved: { project_id: "p", moved_to: "u", moved_at: "", generation: 1 } })).toBeNull();
    expect(unfinished({ import: { targets: [{ outcome: "pending", detail: "the Project was not ready in time" }] } }))
      .toMatch(/still setting the project up: the Project was not ready in time\. Move again/);
    expect(unfinished({ import: { targets: [{ outcome: "not_imported", detail: "no agent is set up here" }] } }))
      .toBe("no agent is set up here");
  });
  it("names the team a split move is still waiting on", () => {
    const r = { import: { targets: [
      { name: "Program office", outcome: "imported" as const },
      { name: "Engine", outcome: "pending" as const },
    ] } };
    expect(unfinished(r)).toBe("The Cluster is still setting Engine up. Move again to finish.");
  });
  it("tells a move as teams from a whole move", () => {
    const m = { project_id: "p", moved_to: "u", moved_at: "", generation: 1 };
    expect(movedAsSplit(m)).toBe(false);
    expect(movedAsSplit({ ...m, targets: [{ project_id: "a", name: "A" }, { project_id: "b", name: "B" }] })).toBe(true);
  });
});
