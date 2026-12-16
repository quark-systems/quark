import { describe, expect, it } from "vitest";
import { limitText, shouldAsk } from "./telemetry";
import { routePattern } from "./analytics";
import type { TelemetryStatus } from "./api";

const off: TelemetryStatus = { level: "off", effective: "off", limit: null, host: "https://us.i.posthog.com", install_id: "i" };

describe("telemetry ask", () => {
  it("asks once, on a build that can send, when nothing decided it", () => {
    expect(shouldAsk(off, false, false, true)).toBe(true);
    expect(shouldAsk(off, true, false, true)).toBe(false);
    expect(shouldAsk(off, false, false, false)).toBe(false);
  });
  it("never asks on a Quark Cluster, where the org's policy decides", () => {
    expect(shouldAsk(off, false, true, true)).toBe(false);
  });
  it("doesn't ask when quarkd's environment decides or a level is chosen", () => {
    expect(shouldAsk({ ...off, limit: "do_not_track" }, false, false, true)).toBe(false);
    expect(shouldAsk({ ...off, level: "usage", effective: "usage" }, false, false, true)).toBe(false);
    expect(shouldAsk(null, false, false, true)).toBe(false);
  });
  it("says why the level in effect differs", () => {
    expect(limitText({ ...off, limit: "do_not_track" })).toMatch(/DO_NOT_TRACK/);
    expect(limitText(off)).toBeNull();
  });
});

describe("routePattern", () => {
  it("keeps the screen and drops ids", () => {
    expect(routePattern("#/p/prj_123/work")).toBe("#/p/:project/work");
    expect(routePattern("#/t/tsk_9")).toBe("#/t/:id");
    expect(routePattern("#/")).toBe("#/");
  });
});
