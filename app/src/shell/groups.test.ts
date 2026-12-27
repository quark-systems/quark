import { describe, expect, it } from "vitest";
import { hiddenIds, leftListGroups, topLevel, unlistedIds, visibleProjects } from "./groups";

const p = (id: string, name: string) => ({ id, name, created_at: "", updated_at: "" });
const t = (id: string, project_id: string, state: any, updated_at = "2026-10-08T00:00:00Z", state_note?: string) =>
  ({ id, project_id, title: id, state, created_at: "", updated_at, state_note });

describe("leftListGroups", () => {
  it("groups unfinished workers under their project, newest first, and counts open decisions", () => {
    const g = leftListGroups(
      { b: p("b", "Beta"), a: p("a", "Alpha") },
      { t1: t("t1", "a", "running", "2026-10-08T01:00:00Z"), t2: t("t2", "a", "needs_decision", "2026-10-08T02:00:00Z", "Asked a question"), t3: t("t3", "a", "done") },
      { d1: { id: "d1", project_id: "a", question: "q", state: "open", opened_at: "" }, d2: { id: "d2", project_id: "a", question: "q", state: "answered", opened_at: "" } },
    );
    expect(g.map((x) => x.project.name)).toEqual(["Alpha", "Beta"]);
    expect(g[0].workers.map((w) => [w.id, w.tone, w.needsYou, w.sub])).toEqual([
      ["t2", "needs-you", true, "Asked a question"], ["t1", "busy", false, "Running"],
    ]);
    expect(g[0].waiting).toBe(1);
    expect(g[0].coordSub).toBe("1 decision · 2 workers");
    expect(g[1].coordSub).toBe("Nothing waiting");
  });
  it("keeps a failed worker for three days, then drops it", () => {
    const now = Date.parse("2026-10-08T00:00:00Z");
    const g = leftListGroups({ a: p("a", "A") }, { f1: t("f1", "a", "failed", "2026-10-07T00:00:00Z"), f2: t("f2", "a", "failed", "2026-10-01T00:00:00Z") }, {}, now);
    expect(g[0].workers.map((w) => [w.id, w.tone])).toEqual([["f1", "failed"]]);
  });
  it("counts only unfinished workers, not the failed or cancelled rows still shown", () => {
    const now = Date.parse("2026-10-08T00:00:00Z");
    const g = leftListGroups({ a: p("a", "A"), b: p("b", "B") }, {
      r1: t("r1", "a", "running", "2026-10-07T12:00:00Z"),
      c1: t("c1", "a", "cancelled", "2026-10-07T00:00:00Z"),
      f1: t("f1", "a", "failed", "2026-10-07T00:00:00Z"),
      c2: t("c2", "b", "cancelled", "2026-10-07T00:00:00Z"),
    }, {}, now);
    expect(g[0].workers.map((w) => w.id)).toEqual(["r1", "c1", "f1"]);
    expect(g[0].coordSub).toBe("1 worker");
    expect(g[1].coordSub).toBe("Nothing waiting");
  });
  it("puts an office's teams under it, and keeps a team whose office is not listed on its own", () => {
    const team = { ...p("t", "Engine"), parent_id: "o" };
    const all = leftListGroups({ o: p("o", "Tempo"), t: team, z: p("z", "Selah") }, {}, {});
    expect(topLevel(all).map((x) => [x.project.id, x.teams.map((y) => y.project.id)])).toEqual([["z", []], ["o", ["t"]]]);
    expect(topLevel(leftListGroups({ t: team }, {}, {})).map((x) => x.project.id)).toEqual(["t"]);
  });
  it("leaves archived projects out", () => {
    const g = leftListGroups({ a: p("a", "A"), b: { ...p("b", "B"), archived_at: "2026-10-18T00:00:00Z" } }, { t1: t("t1", "b", "running") }, {});
    expect(g.map((x) => x.project.id)).toEqual(["a"]);
  });
});

describe("hidden projects", () => {
  const projects = {
    a: p("a", "A"),
    h: { ...p("h", "Hidden"), hidden: true },
    z: { ...p("z", "Archived"), archived_at: "2026-10-18T00:00:00Z" },
  };

  it("names the hidden ones", () => {
    expect([...hiddenIds(projects)]).toEqual(["h"]);
  });

  it("leaves archived and hidden out of the lists, and reveals only the hidden ones", () => {
    expect([...unlistedIds(projects)].sort()).toEqual(["h", "z"]);
    expect([...unlistedIds(projects, true)]).toEqual(["z"]);
  });

  it("keeps a hidden project out of the left list until it is revealed", () => {
    expect(leftListGroups(visibleProjects(projects, false), {}, {}).map((g) => g.project.id)).toEqual(["a"]);
    expect(leftListGroups(visibleProjects(projects, true), {}, {}).map((g) => g.project.id)).toEqual(["a", "h"]);
  });
});
