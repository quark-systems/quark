import { describe, expect, it } from "vitest";
import { limitText, shouldAsk } from "./telemetry";
import { apiPattern, routePattern, urlPattern } from "./analytics";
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

describe("apiPattern", () => {
  it("keeps route words and hides ids, names and the query", () => {
    expect(apiPattern("/v1/projects/prj_01ab/tasks/tsk_9/messages?x=secret"))
      .toBe("/v1/projects/:id/tasks/:id/messages");
    expect(apiPattern("/v1/settings/harness-defaults")).toBe("/v1/settings/harness-defaults");
    expect(apiPattern("/v1/projects/prj_1/artifacts/bGlicmFyeS9wbGFuLm1k")).toBe("/v1/projects/:id/artifacts/:id");
    expect(apiPattern("/v1/pull-requests/42/merge")).toBe("/v1/pull-requests/:id/merge");
    expect(apiPattern("/v1/projects/My%20Plan")).toBe("/v1/projects/:id");
  });
});

describe("urlPattern", () => {
  it("hides ids in the console's paths and the app's hash routes", () => {
    expect(urlPattern("https://cloud.example/console/org_01ab/projects")).toBe("https://cloud.example/console/:id/projects");
    expect(urlPattern("tauri://localhost/index.html#/p/prj_1/work")).toBe("tauri://localhost/index.html#/p/:project/work");
  });
});

describe("canSend", () => {
  it("needs a key from the build or from the Quark Cloud a runtime belongs to", async () => {
    const { canSend } = await import("./analytics");
    const s = { level: "off", effective: "off", limit: null, host: "h", install_id: "i" } as const;
    expect(canSend({ ...s })).toBe(false);
    expect(canSend({ ...s, key: "phc_cloud" })).toBe(true);
    expect(canSend(null)).toBe(false);
  });
});
