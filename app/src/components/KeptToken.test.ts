import { describe, expect, it } from "vitest";
import { badToken, keptText } from "./KeptToken";

describe("kept tokens", () => {
  it("are one word", () => {
    expect(badToken("github_pat_11AB")).toBe(false);
    expect(badToken("  sk-ant-oat01-x  ")).toBe(false);
    for (const t of ["a b", 'a"b', "a\\b"]) expect(badToken(t)).toBe(true);
  });
  it("show only their last characters and when they were set", () => {
    const text = keptText({ hint: "1234", set_at: new Date(Date.now() - 3 * 86400_000).toISOString() });
    expect(text).toMatch(/^Kept, ends in 1234, set /);
  });
});
