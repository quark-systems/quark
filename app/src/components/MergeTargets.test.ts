import { describe, expect, it } from "vitest";
import { forgePath } from "./MergeTargets";

describe("forgePath", () => {
  it("reads owner/repo from clone URLs as quarkd does", () => {
    expect(forgePath("https://github.com/o/r.git")).toBe("o/r");
    expect(forgePath("git@github.com:o/r.git")).toBe("o/r");
    expect(forgePath("ssh://git@github.com/o/r.git")).toBe("o/r");
    expect(forgePath("https://gitlab.com/g/s/r")).toBe("g/s/r");
    expect(forgePath("/srv/local.git")).toBeNull();
    expect(forgePath("https://github.com/r")).toBeNull();
  });
});
