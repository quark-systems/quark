import { describe, expect, it } from "vitest";
import { railFor } from "./activityRail";

describe("railFor", () => {
  it("branches a worker off where it starts and rejoins where it ends", () => {
    const { rows, lanes } = railFor([
      {},
      { starts: "a" },
      { worker: "a" },
      { starts: "b" },
      { worker: "b", ends: true },
      { worker: "a", ends: true },
      {},
    ]);
    expect(lanes).toBe(3);
    expect(rows[1].link).toEqual({ lane: 1, kind: "fork" });
    expect(rows[1].segs).toContainEqual({ lane: 1, from: "dot", to: "bottom" });
    expect(rows[2].lane).toBe(1);
    expect(rows[3].link).toEqual({ lane: 2, kind: "fork" });
    expect(rows[3].segs).toContainEqual({ lane: 1, from: "top", to: "bottom" });
    expect(rows[4]).toMatchObject({ lane: 2, link: { lane: 2, kind: "merge" } });
    expect(rows[4].segs).toContainEqual({ lane: 2, from: "top", to: "dot" });
    expect(rows[5].link).toEqual({ lane: 1, kind: "merge" });
    // Nothing runs beside the main lane once both finished.
    expect(rows[6].segs).toEqual([{ lane: 0, from: "top", to: "dot" }]);
  });

  it("gives a worker started before the window a lane from the top, and reuses freed lanes", () => {
    const { rows } = railFor([{ worker: "old" }, { worker: "old", ends: true }, { starts: "new" }, { worker: "new" }]);
    expect(rows[0].lane).toBe(1);
    expect(rows[0].segs).toContainEqual({ lane: 1, from: "top", to: "bottom" });
    expect(rows[2].link).toEqual({ lane: 1, kind: "fork" });
    expect(rows[3].lane).toBe(1);
  });

  it("shares the last lane when more workers run than there are lanes", () => {
    const { rows, lanes } = railFor(["a", "b", "c", "d", "e"].map((w) => ({ starts: w })));
    expect(rows[4].link?.lane).toBe(3);
    expect(lanes).toBe(4);
  });
});
