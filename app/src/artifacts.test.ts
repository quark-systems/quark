import { describe, expect, it } from "vitest";
import type { Artifact } from "./api";
import { libraryList, makerOf, parseCsv, parsePublished, sortRows, taskArtifacts, toTable } from "./artifacts";

const art = (id: string, over: Partial<Artifact> = {}): Artifact => ({
  id, project_id: "p", slug: id, title: id, kind: "doc", created_by: "user", current_version: 1,
  file_name: "x.md", mime: "text/markdown", bytes: 1, pinned: false, created_at: "2026-12-05T00:00:00Z",
  updated_at: "2026-12-05T00:00:00Z", ...over,
});

describe("library", () => {
  it("puts pinned first, then the most recent, and filters", () => {
    const all = {
      a: art("a", { updated_at: "2026-12-05T01:00:00Z" }),
      b: art("b", { pinned: true }),
      c: art("c", { updated_at: "2026-12-05T02:00:00Z", kind: "image", created_by: "task:t1", task_id: "t1" }),
      d: art("d", { archived_at: "2026-12-05T03:00:00Z" }),
      e: art("e", { project_id: "other" }),
    };
    expect(libraryList(all, "p").map((a) => a.id)).toEqual(["b", "c", "a"]);
    expect(libraryList(all, "p", { kind: "image" }).map((a) => a.id)).toEqual(["c"]);
    expect(libraryList(all, "p", { by: "worker" }).map((a) => a.id)).toEqual(["c"]);
    expect(libraryList(all, "p", { q: "B" }).map((a) => a.id)).toEqual(["b"]);
    expect(taskArtifacts(all, "t1").map((a) => a.id)).toEqual(["c"]);
  });

  it("names who made it", () => {
    expect(makerOf("coordinator", {})).toEqual({ kind: "coordinator", label: "Coordinator" });
    expect(makerOf("task:t1", { t1: { title: "Fix login" } })).toEqual({ kind: "worker", label: "Fix login", taskId: "t1" });
    expect(makerOf("user", {}).label).toBe("You");
  });

  it("reads what a publish answered", () => {
    expect(parsePublished('Published doc "Plan \\"v2\\"" as plan version 2 (art_01ab, library/plan/plan.md).'))
      .toEqual({ kind: "doc", title: 'Plan \\"v2\\"', slug: "plan", version: 2, id: "art_01ab" });
    expect(parsePublished("Recorded.")).toBeNull();
    expect(parsePublished(undefined)).toBeNull();
  });
});

describe("data tables", () => {
  it("parses CSV with quotes and newlines", () => {
    expect(parseCsv('a,b\n"x, y","say ""hi""\nthere"\r\n1,2')).toEqual([["a", "b"], ["x, y", 'say "hi"\nthere'], ["1", "2"]]);
  });
  it("reads CSV, TSV and JSON arrays", () => {
    expect(toTable("name,n\nx,1\n\n", "r.csv")).toEqual({ columns: ["name", "n"], rows: [["x", "1"]], truncated: false });
    expect(toTable("a\tb\n1\t2", "r.tsv")!.rows).toEqual([["1", "2"]]);
    expect(toTable('[{"a":1},{"b":{"c":2}}]', "r.json")).toEqual({ columns: ["a", "b"], rows: [["1", ""], ["", '{"c":2}']], truncated: false });
    expect(toTable("[[1,2],[3]]", "r.json")!.columns).toEqual(["1", "2"]);
    expect(toTable('{"a":1}', "r.json")).toBeNull();
  });
  it("sorts numbers as numbers and filters", () => {
    const rows = [["b", "10"], ["a", "9"], ["c", "x"]];
    expect(sortRows(rows, 1, false).map((r) => r[0])).toEqual(["a", "b", "c"]);
    expect(sortRows(rows, 0, true).map((r) => r[0])).toEqual(["c", "b", "a"]);
    expect(sortRows(rows, null, false, "A")).toEqual([["a", "9"]]);
  });
});
