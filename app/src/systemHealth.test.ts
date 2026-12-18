import { describe, expect, it } from "vitest";
import type { HealthCheck, SystemHealth } from "./api";
import { actionHref, bannerChecks, bannerTone, newTrouble, sinceLabel } from "./systemHealth";

const check = (id: string, over: Partial<HealthCheck> = {}): HealthCheck => ({
  id, area: "workers", state: "watching", blocks_work: false, title: id, summary: "", ...over,
});
const health = (checks: HealthCheck[], level: SystemHealth["level"] = checks.length ? "degraded" : "ok"): SystemHealth =>
  ({ level, headline: "", checks, checked_at: "2026-12-18T16:00:00Z" });

describe("system health", () => {
  it("bannerChecks keeps what stops work, waits on someone, or is being repaired", () => {
    const h = health([
      check("waiting"),
      check("hosts.repairing", { state: "repairing" }),
      check("account.a.signed_out", { state: "needs_you" }),
      check("machine.tmux", { state: "needs_you", blocks_work: true }),
    ]);
    expect(bannerChecks(h).map((c) => c.id)).toEqual(["hosts.repairing", "account.a.signed_out", "machine.tmux"]);
    expect(bannerChecks(null)).toEqual([]);
  });

  it("bannerTone is info only while Quark repairs on its own", () => {
    expect(bannerTone([check("r", { state: "repairing" })])).toBe("info");
    expect(bannerTone([check("r", { state: "repairing", blocks_work: true })])).toBe("danger");
    expect(bannerTone([check("n", { state: "needs_you" })])).toBe("danger");
  });

  it("newTrouble lists only checks that just appeared", () => {
    const before = health([check("a")]);
    const after = health([check("a"), check("b")]);
    expect(newTrouble(before, after).map((c) => c.id)).toEqual(["b"]);
    expect(newTrouble(null, after).map((c) => c.id)).toEqual(["a", "b"]);
  });

  it("actionHref opens the screen that fixes it", () => {
    expect(actionHref("accounts")).toBe("#/accounts");
    expect(actionHref("hosts")).toBe("#/hosts");
    expect(actionHref("setup")).toBe("#/setup");
    expect(actionHref("project:prj_1")).toBe("#/p/prj_1");
    expect(actionHref("elsewhere")).toBeNull();
  });

  it("sinceLabel says how long", () => {
    const now = Date.parse("2026-12-18T16:00:00Z");
    expect(sinceLabel("2026-12-18T15:48:00Z", now)).toBe("for 12m");
    expect(sinceLabel("2026-12-18T13:00:00Z", now)).toBe("for 3h");
    expect(sinceLabel("2026-12-18T16:00:00Z", now)).toBe("just now");
    expect(sinceLabel(null, now)).toBeUndefined();
  });
});
