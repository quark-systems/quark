import { describe, expect, it } from "vitest";
import { buttonClass } from "./button";

describe("buttonClass", () => {
  it("gives an icon-only button no side padding, so its 16px icon keeps its size", () => {
    const icon = buttonClass("quiet", "extra", true).split(" ");
    expect(icon).toContain("p-0");
    expect(icon).toContain("size-[30px]");
    expect(icon.some((c) => /^px-/.test(c))).toBe(false);
  });
  it("pads a text button", () => {
    expect(buttonClass("secondary").split(" ")).toContain("px-3");
  });
});
