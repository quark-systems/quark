import { describe, expect, it } from "vitest";
import { shouldWelcome } from "./ClusterWelcome";

describe("the Cluster welcome", () => {
  it("greets someone on a Cluster who owns none of its projects", () => {
    expect(shouldWelcome(true, "usr_sam", {})).toBe(true);
    // Others' projects, or ones nobody owns, don't count.
    expect(shouldWelcome(true, "usr_sam", { p1: "usr_matt", p2: null })).toBe(true);
    expect(shouldWelcome(true, "usr_sam", { p1: "usr_matt", p2: "usr_sam" })).toBe(false);
  });
  it("never shows off a Cluster, or before it knows who you are", () => {
    expect(shouldWelcome(false, "usr_sam", {})).toBe(false);
    expect(shouldWelcome(true, null, {})).toBe(false);
  });
});
