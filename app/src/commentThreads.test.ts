import { describe, expect, it } from "vitest";
import type { ArtifactComment } from "./api";
import { anchorKind, changedText, findAnchor, layoutMargin, numberThreads, splitThreads, threadPill } from "./commentThreads";

const c = (id: string, over: Partial<ArtifactComment> = {}): ArtifactComment => ({
  id, project_id: "p", artifact_id: "a", version: 1, body: id, author: "user", state: "done", created_at: `2026-12-09T10:00:0${id.length}Z`,
  chat_id: "sc", ...over,
});

describe("comment threads", () => {
  it("say their state in one word, with the version a change made", () => {
    expect(threadPill({ state: "working" })).toEqual({ state: "busy", label: "Working" });
    expect(threadPill({ state: "done", edit_version: 3 })).toEqual({ state: "done", label: "Done · v3" });
    expect(threadPill({ state: "done" }).label).toBe("Answered");
    expect(threadPill({ state: "needs_you" }).state).toBe("needs");
    expect(threadPill({ state: "queued" }).state).toBe("queued");
  });

  it("name what they are on", () => {
    expect(anchorKind({ quote: "x" })).toBe("Words");
    expect(anchorKind({ quote: "x", element: "h2:nth-of-type(1)" })).toBe("Element");
    expect(anchorKind(null)).toBe("Whole artifact");
  });

  it("keep their numbers and fold resolved ones apart", () => {
    const list = [c("bb", { state: "resolved" }), c("a"), c("ccc")];
    expect([...numberThreads(list)]).toEqual([["a", 1], ["bb", 2], ["ccc", 3]]);
    const { open, resolved } = splitThreads(list);
    expect(open.map((x) => x.id)).toEqual(["a", "ccc"]);
    expect(resolved.map((x) => x.id)).toEqual(["bb"]);
  });

  it("find their words again with the context that still matches", () => {
    expect(findAnchor("a cat,  a cat", { quote: "cat", prefix: ", a " })).toEqual({ at: 9, length: 3 });
    expect(findAnchor("a cat", { quote: "cat", prefix: "nope " })).toEqual({ at: 2, length: 3 });
    expect(findAnchor("a cat", { quote: "dog" })).toBeNull();
  });

  it("sit level with their spots and slide down rather than overlap", () => {
    const tops = layoutMargin([
      { id: "a", want: 100, height: 80 },
      { id: "b", want: 120, height: 50 },
      { id: "c", want: null, height: 40 },
      { id: "d", want: 400, height: 40 },
    ]);
    expect(tops.get("a")).toBe(100);
    expect(tops.get("b")).toBe(188);
    expect(tops.get("d")).toBe(400);
    expect(tops.get("c")).toBe(448);
  });

  it("mark the words a change wrote", () => {
    expect(changedText({ edits: [{ find: "x", replace: " top  two\nreasons " }, { find: "y", replace: "" }] })).toEqual(["top two reasons"]);
  });
});
