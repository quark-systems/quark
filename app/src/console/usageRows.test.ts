import { describe, expect, it } from "vitest";
import { compare, gib, lastDays, usageCsv } from "./usageRows";

describe("usage in words", () => {
  it("reads storage as GiB or MiB", () => {
    expect(gib(38 * 2 ** 30)).toBe("38 GiB");
    expect(gib(1.5 * 2 ** 30)).toBe("1.5 GiB");
    expect(gib(512 * 2 ** 20)).toBe("512 MiB");
    expect(gib(null)).toBe("—");
  });
  it("compares with last month at the same point, or says nothing", () => {
    expect(compare(112, 100, "2026-12-01")).toMatch(/^12% more than \S+ at this point$/);
    expect(compare(50, 100, "2026-12-01")).toMatch(/^50% less than /);
    expect(compare(50, 0, "2026-12-01")).toBeNull();
    expect(compare(50, undefined, "2026-12-01")).toBeNull();
  });
  it("lists the last days, with 0 for days asleep", () => {
    const u = { from: "2026-12-01", to: "2026-12-31", clusters: { dp_1: { awake_hours: 5, days: [{ day: "2026-12-14", hours: 3 }, { day: "2026-12-12", hours: 2 }] } } };
    expect(lastDays(u, "dp_1", new Date("2026-12-14T08:00:00Z"), 3)).toEqual([{ day: "2026-12-12", hours: 2 }, { day: "2026-12-13", hours: 0 }, { day: "2026-12-14", hours: 3 }]);
    expect(lastDays(null, "dp_1", new Date("2026-12-14T08:00:00Z"), 2).map((d) => d.hours)).toEqual([0, 0]);
  });
});

describe("usage as CSV", () => {
  const row = { person: "Leo Marsh", login: "leo-marsh", state: "Can't wake", hours: 41.25, projects: 1, lastAwake: "2026-12-14T20:14:00Z", id: "dp_2" };
  it("writes one runtime a row, and storage only when it is known", () => {
    expect(usageCsv([row])).toBe("Person,GitHub,Runtime,Awake hours,Projects,Last awake,Runtime ID\nLeo Marsh,leo-marsh,Can't wake,41.3,1,2026-12-14T20:14:00Z,dp_2\n");
    expect(usageCsv([{ ...row, storageBytes: 6 * 2 ** 30 }]).split("\n")[1]).toContain(",1,6.0,");
  });
  it("quotes commas and keeps formulas as text", () => {
    expect(usageCsv([{ ...row, person: "Marsh, Leo", login: "=cmd()" }]).split("\n")[1]).toMatch(/^"Marsh, Leo",'=cmd\(\),/);
  });
});
