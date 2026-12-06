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

describe("unifiedDiff", () => {
  it("diffs two versions into hunks the diff view reads", async () => {
    const { unifiedDiff, lineEdits } = await import("./artifacts");
    const { parseUnifiedDiff } = await import("./components/diff/model");
    expect(lineEdits(["a", "b", "c"], ["a", "x", "c"]).map((o) => o.kind)).toEqual(["ctx", "del", "add", "ctx"]);
    const before = Array.from({ length: 20 }, (_, i) => `line ${i + 1}`).join("\n") + "\n";
    const after = before.replace("line 3\n", "line three\n").replace("line 18\n", "") + "line 21\n";
    const text = unifiedDiff(before, after, "library/p/plan.md", "library/p/plan.md");
    const [f] = parseUnifiedDiff(text);
    expect(f.path).toBe("library/p/plan.md");
    expect([f.adds, f.dels]).toEqual([2, 2]);
    expect(f.lines.filter((l) => l.kind === "hunk")).toHaveLength(2);
    const added = f.lines.filter((l) => l.kind === "add");
    expect(added.map((l) => [l.text, l.new])).toEqual([["line three", 3], ["line 21", 20]]);
    expect(f.lines.find((l) => l.kind === "del" && l.text === "line 18")?.old).toBe(18);
    // Identical texts have no hunks; an empty side is all adds.
    expect(parseUnifiedDiff(unifiedDiff("same\n", "same\n", "a", "a"))[0]?.lines ?? []).toHaveLength(0);
    expect(parseUnifiedDiff(unifiedDiff("", "one\ntwo\n", "a", "a"))[0].adds).toBe(2);
  });
});

describe("splitMermaid", () => {
  it("cuts markdown at mermaid fences only", async () => {
    const { splitMermaid } = await import("./artifacts");
    const md = "# Plan\n\n```mermaid\ngraph TD; A-->B\n```\n\nThen:\n\n```js\nx()\n```\n";
    expect(splitMermaid(md)).toEqual([
      { kind: "md", text: "# Plan\n\n" },
      { kind: "mermaid", text: "graph TD; A-->B\n" },
      { kind: "md", text: "\n\nThen:\n\n```js\nx()\n```\n" },
    ]);
    expect(splitMermaid("no diagrams")).toEqual([{ kind: "md", text: "no diagrams" }]);
  });
});

describe("comments", () => {
  it("says what was commented, where, and how to close it", async () => {
    const { commentMessage, anchorFor, orderComments } = await import("./artifacts");
    const msg = commentMessage({ title: "Plan", project_id: "p", slug: "plan" },
      { id: "cmt_1", version: 2, body: " Make it two \n", anchor: { quote: "three\nsteps" } }, "#/p/p/a/plan");
    expect(msg.split("\n")).toEqual([
      'About "Plan" (#/p/p/a/plan):', 'Comment cmt_1 on version 2, on "three steps":', "Make it two", "",
      "Publish a new version if it needs a change, then resolve_comment cmt_1 with a note saying what you did.",
    ]);
    expect(anchorFor("We roll out in   three steps, then wait.", "three steps")).toEqual({ quote: "three steps", prefix: "We roll out in ", suffix: ", then wait." });
    expect(anchorFor("abc", "zzz")).toEqual({ quote: "zzz" });
    expect(anchorFor("abc", "  ")).toBeNull();
    const c = (id: string, state: "open" | "sent" | "resolved", at: string) => ({ id, state, created_at: at } as never);
    expect(orderComments([c("a", "resolved", "3"), c("b", "open", "1"), c("c", "sent", "2")]).map((x: { id: string }) => x.id)).toEqual(["c", "b", "a"]);
  });
});
