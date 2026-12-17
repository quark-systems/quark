import { describe, expect, it } from "vitest";
import { changesSince, releaseOf, releasesBehind } from "./releaseRows";
import type { CloudRelease } from "./api";

const rel = (id: string, version: string, commit: string, pr: number): CloudRelease =>
  ({ id, version, commit, deployed_at: "2026-12-17T00:00:00Z", changes: [{ pr, title: `pr ${pr}` }] });
const list = [rel("2026.12.17.2", "0.5.0+52.gbbbbbbbbbbbb", "bbbbbbbbbbbb0000", 2), rel("2026.12.17.1", "0.5.0+51.gaaaaaaaaaaaa", "aaaaaaaaaaaa0000", 1)];

describe("runtime releases", () => {
  it("finds a runtime's release by version, then by commit", () => {
    expect(releaseOf("0.5.0+51.gaaaaaaaaaaaa", list)?.id).toBe("2026.12.17.1");
    expect(releaseOf("0.5.0+gbbbbbbbbbbbb", list)?.id).toBe("2026.12.17.2");
    expect(releaseOf("0.5.0", list)).toBeNull();
    expect(releaseOf(null, list)).toBeNull();
  });
  it("counts releases behind and what an upgrade brings", () => {
    expect(releasesBehind(list[1], list)).toBe(1);
    expect(releasesBehind(list[0], list)).toBe(0);
    expect(changesSince(list[1], list).map((c) => c.pr)).toEqual([2]);
    expect(changesSince(null, list).map((c) => c.pr)).toEqual([2, 1]);
  });
});
