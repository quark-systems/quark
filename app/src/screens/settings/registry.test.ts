import { describe, expect, it } from "vitest";
import { GROUPS, SETTINGS, matches, suggest, visible } from "./registry";
import { settingStates } from "./states";
import type { Project, ProjectAutomation, ProjectSettings } from "../../api";

describe("settings registry", () => {
  it("puts every setting in a known group, once", () => {
    const ids = SETTINGS.map((s) => s.id);
    expect(new Set(ids).size).toBe(ids.length);
    for (const s of SETTINGS) expect(GROUPS.map((g) => g.id)).toContain(s.group);
    for (const g of GROUPS) expect(SETTINGS.some((s) => s.group === g.id)).toBe(true);
  });

  it("finds a setting by the words people use, not only its title", () => {
    const auto = SETTINGS.find((s) => s.id === "merge-when-green")!;
    expect(matches(auto, "automerge")).toBe(true);
    expect(matches(auto, "AUTO MERGE")).toBe(true);
    expect(matches(auto, "persona")).toBe(false);
    expect(visible("model", "all", {}).map((s) => s.id)).toContain("agent");
  });

  it("filters by state and by what commits to the project repo", () => {
    expect(visible("", "commits", {}).map((s) => s.id)).toEqual(["dispatch-rules", "holdout"]);
    expect(visible("", "changed", { hide: { changed: true } }).map((s) => s.id)).toEqual(["hide"]);
    expect(visible("", "attention", { gates: { attention: "bad yaml" } }).map((s) => s.id)).toEqual(["gates"]);
  });

  it("suggests sections first, then settings with the title match first", () => {
    const s = suggest("merg", {});
    expect(s[0]).toMatchObject({ kind: "group", group: { id: "merging" } });
    const settings = s.filter((x) => x.kind === "setting").map((x) => x.kind === "setting" && x.setting.id);
    expect(settings.slice(0, 2)).toEqual(["merge-when-green", "merge-targets"]);
  });

  it("suggests what needs attention before the usual ones when the box is empty", () => {
    const s = suggest("", { holdout: { attention: "no tests" } });
    expect(s[0]).toMatchObject({ kind: "setting", setting: { id: "holdout" } });
    expect(s.length).toBeGreaterThan(1);
  });
});

describe("settingStates", () => {
  const project = { id: "p", name: "P" } as Project;
  const settings = {
    project_id: "p", standing_approval: false, delivery: "gated", compaction: { auto: true, at_percent: 70 },
    verification: { sources: [{ source: "app", checks: [], holdout: { enabled: true, categories: [] } }] },
    dispatch: { source: "defaults", rules: 1, default_candidates: 1 }, memory: { entries: 0, proposals_to_review: 0 },
  } as unknown as ProjectSettings;
  const automation = { project_id: "p", inbox: [], rules: [], away: { posture: "present", digest_secs: 3600, routes: [], waiting: 0, held: 0 } } as unknown as ProjectAutomation;

  it("marks nothing changed for a new project, and flags holdout with no tests", () => {
    const st = settingStates(project, settings, automation, null);
    expect(Object.entries(st).filter(([, v]) => v.changed)).toEqual([]);
    expect(st.holdout.attention).toMatch(/no tests/);
  });

  it("marks what differs from a new project", () => {
    const st = settingStates({ ...project, standing_approval: true, hidden: true }, { ...settings, compaction: { auto: true, at_percent: 50 } },
      { ...automation, away: { ...automation.away, digest_secs: 600 } }, null);
    expect(st["merge-when-green"].changed).toBe(true);
    expect(st.hide.changed).toBe(true);
    expect(st.compaction.changed).toBe(true);
    expect(st.away.changed).toBe(true);
  });
});
