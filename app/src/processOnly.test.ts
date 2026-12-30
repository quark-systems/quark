import { describe, expect, it } from "vitest";
import { processOnlyLine } from "./processOnly";

describe("processOnlyLine", () => {
  it("wrapped: started with its own process list", () => {
    expect(processOnlyLine({ state: "wrapped" })).toEqual({ kind: "wrapped" });
  });
  it("fallback: started without it, with the reason, whatever the task's state", () => {
    expect(processOnlyLine({ state: "fallback", reason: "no bubblewrap" }))
      .toEqual({ kind: "fallback", reason: "no bubblewrap" });
    expect(processOnlyLine({ state: "fallback" })).toEqual({ kind: "fallback", reason: null });
    expect(processOnlyLine({ state: "fallback", reason: null })).toEqual({ kind: "fallback", reason: null });
  });
  it("off shows nothing", () => {
    expect(processOnlyLine({ state: "off" })).toBeNull();
  });
  it("unknown shows nothing, and is never worded as off", () => {
    expect(processOnlyLine({ state: "unknown" })).toBeNull();
  });
  it("missing, null and undefined show nothing", () => {
    expect(processOnlyLine(undefined)).toBeNull();
    expect(processOnlyLine(null)).toBeNull();
  });
  it("a state this version does not know shows nothing", () => {
    expect(processOnlyLine({ state: "contained" })).toBeNull();
    expect(processOnlyLine({ state: "" })).toBeNull();
  });
});
