import { describe, expect, it } from "vitest";
import { IN_USE_FOR, inUse } from "./activity";

describe("inUse", () => {
  it("counts a visible tab with recent input", () => {
    expect(inUse(1_000_000, 1_000_000 - 60_000, true)).toBe(true);
  });
  it("doesn't count a hidden tab", () => {
    expect(inUse(1_000_000, 1_000_000, false)).toBe(false);
  });
  it("doesn't count a tab nobody touched for a while", () => {
    expect(inUse(1_000_000 + IN_USE_FOR, 1_000_000, true)).toBe(false);
  });
});
