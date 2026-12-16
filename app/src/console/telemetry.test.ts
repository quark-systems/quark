import { describe, expect, it } from "vitest";
import type { OrgTelemetry } from "./api";
import { allowedLevels, noticeLines, policyOk } from "./Telemetry";

const t = (policy: Partial<OrgTelemetry["policy"]>, level: OrgTelemetry["me"]["level"] = "usage"): OrgTelemetry => ({
  enabled: true,
  policy: { default: "usage", floor: "off", max: "content", set_by: null, set_at: null, ...policy },
  me: { chosen: null, level, agreed: null, agreed_at: null, notice_due: true, agreement_required: false },
});

describe("an org's telemetry policy", () => {
  it("keeps required ≤ default ≤ highest", () => {
    expect(policyOk({ default: "usage", floor: "off", max: "content" })).toBe(true);
    expect(policyOk({ default: "usage", floor: "usage", max: "usage" })).toBe(true);
    expect(policyOk({ default: "off", floor: "usage", max: "content" })).toBe(false);
    expect(policyOk({ default: "content", floor: "off", max: "usage" })).toBe(false);
  });
  it("lets a member pick only inside it", () => {
    expect(allowedLevels({ floor: "off", max: "content" })).toEqual(["off", "usage", "content"]);
    expect(allowedLevels({ floor: "usage", max: "usage" })).toEqual(["usage"]);
  });
  it("tells a member what is shared and what is required", () => {
    const required = noticeLines(t({ floor: "usage", max: "usage" }));
    expect(required.join(" ")).toContain("requires at least usage");
    expect(required.join(" ")).toContain("can't change it");
    const open = noticeLines(t({}));
    expect(open.join(" ")).not.toContain("requires");
    expect(open.join(" ")).toContain("between off and usage and content");
    expect(open.join(" ")).toContain("PostHog");
  });
});
