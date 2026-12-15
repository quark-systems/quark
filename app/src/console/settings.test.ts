import { describe, expect, it } from "vitest";
import { ApiError } from "./api";
import { slugOk, slugRefusal } from "./Settings";

describe("an org's short name", () => {
  it("is lower case letters, digits and single dashes", () => {
    expect(slugOk("acme-robotics")).toBe(true);
    expect(slugOk("a")).toBe(false);
    expect(slugOk("Acme")).toBe(false);
    expect(slugOk("acme--robotics")).toBe(false);
  });
  it("says a taken one is taken, and which one is free", () => {
    expect(slugRefusal(new ApiError("slug is taken", 409, "slug_taken", { suggestion: "acme-2" }))).toBe("Another org uses that short name. acme-2 is free.");
    expect(slugRefusal(new ApiError("slug is taken", 409, "slug_taken"))).toBe("Another org uses that short name.");
    expect(slugRefusal(new Error("Quark Cloud answered 500"))).toBe("Quark Cloud answered 500");
  });
});
