import { describe, expect, it } from "vitest";
import { GROUPS, SETTINGS, matches, suggest, visible } from "./registry";
import { cloudAccountLost, cloudAccountState, hasCloudChoice, settingStates } from "./states";
import { cloudChoiceLabel } from "../../components/ProjectCloudAccount";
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
    expect(visible("", "commits", {}).map((s) => s.id)).toEqual(["dispatch-rules", "holdout", "review-loop"]);
    expect(visible("", "changed", { hide: { changed: true } }).map((s) => s.id)).toEqual(["hide"]);
    expect(visible("", "attention", { gates: { attention: "bad yaml" } }).map((s) => s.id)).toEqual(["gates"]);
  });

  it("suggests sections first, then settings with the title match first", () => {
    const s = suggest("merg", {});
    expect(s[0]).toMatchObject({ kind: "group", group: { id: "merging" } });
    const settings = s.filter((x) => x.kind === "setting").map((x) => x.kind === "setting" && x.setting.id);
    expect(settings.slice(0, 4)).toEqual(["merge-when-green", "merge-cooldown", "recheck-before-merge", "merge-targets"]);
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
    expect(st["recheck-before-merge"]).toBeUndefined();
    const sameFiles = settingStates({ ...project, merge_recheck: "same_files" }, settings, automation, null);
    expect(sameFiles["recheck-before-merge"].changed).toBe(true);
    expect(st.hide.changed).toBe(true);
    expect(st.compaction.changed).toBe(true);
    expect(st.away.changed).toBe(true);
  });
});

describe("a project's cloud account", () => {
  const dev = { id: "ca_1", name: "Acme dev", account: "404040404040", provider: "aws" };
  it("is offered only when there is something to pick or something picked", () => {
    expect(hasCloudChoice({ account: null, accounts: [] })).toBe(false);
    expect(hasCloudChoice({ account: null, accounts: [dev] })).toBe(true);
    expect(hasCloudChoice({ account: "ca_9", accounts: [] })).toBe(true);
  });
  it("needs attention once the chosen account is gone or refused to the owner", () => {
    expect(cloudAccountLost({ account: "ca_1", accounts: [dev] })).toBe(false);
    expect(cloudAccountLost({ account: "ca_1", accounts: [dev], unavailable: true })).toBe(true);
    expect(cloudAccountLost({ account: "ca_9", accounts: [dev] })).toBe(true);
    expect(cloudAccountState({ account: null, accounts: [dev] })).toEqual({});
    expect(cloudAccountState({ account: "ca_1", accounts: [dev] })).toEqual({ "cloud-account": { changed: true } });
    expect(cloudAccountState({ account: "ca_9", accounts: [dev] })["cloud-account"].attention).toMatch(/no longer be used/);
  });
  it("names an account so two can be told apart", () => {
    expect(cloudChoiceLabel(dev)).toBe("AWS · Acme dev (…4040)");
  });
});
