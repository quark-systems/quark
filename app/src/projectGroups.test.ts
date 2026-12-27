import { describe, expect, it } from "vitest";
import type { Project, ProjectLink } from "./api";
import { groupOf, officeChoices, officeOf, teamsOf, waitsOf } from "./projectGroups";

const p = (id: string, name: string, extra: Partial<Project> = {}) => ({ id, name, ...extra }) as Project;

describe("project groups", () => {
  const projects = Object.fromEntries([
    p("office", "Tempo"),
    p("b", "Engine", { parent_id: "office" }),
    p("a", "Agent access", { parent_id: "office" }),
    p("gone", "Old team", { parent_id: "office", archived_at: "2026-12-01T00:00:00Z" }),
    p("solo", "Selah"),
  ].map((x) => [x.id, x]));

  it("lists an office's live teams by name", () => {
    expect(teamsOf(projects, "office").map((t) => t.id)).toEqual(["a", "b"]);
    expect(teamsOf(projects, "solo")).toEqual([]);
  });

  it("finds a team's office", () => {
    expect(officeOf(projects, "a")?.name).toBe("Tempo");
    expect(officeOf(projects, "solo")).toBeNull();
  });

  it("offers only top-level Projects, and none to an office", () => {
    expect(officeChoices(projects, "solo").map((x) => x.id)).toEqual(["office"]);
    expect(officeChoices(projects, "a").map((x) => x.id)).toEqual(["solo", "office"]);
    expect(officeChoices(projects, "office")).toEqual([]);
  });

  it("finds the whole group from a team or its office", () => {
    for (const id of ["a", "office"]) {
      const g = groupOf(projects, id)!;
      expect(g.office.id).toBe("office");
      expect(g.teams.map((t) => t.id)).toEqual(["a", "b"]);
    }
    expect(groupOf(projects, "solo")).toBeNull();
    expect(groupOf(projects, "missing")).toBeNull();
  });
});

describe("waitsOf", () => {
  const l = (project_id: string, issue_id: string, depends_on_project: string, depends_on_issue: string, resolved_at?: string) =>
    ({ project_id, issue_id, depends_on_project, depends_on_issue, kind: "blocks", created_at: "", resolved_at }) as ProjectLink;

  it("counts waiting issues once each per project, both ways, and leaves out settled links", () => {
    const w = waitsOf([l("a", "1", "b", "x"), l("a", "1", "b", "y"), l("a", "2", "b", "x"), l("a", "3", "c", "z"), l("a", "4", "c", "z", "2026-12-01"), l("d", "9", "a", "1")], "a");
    expect(w).toEqual({ on: [{ project: "b", issues: 2 }, { project: "c", issues: 1 }], by: [{ project: "d", issues: 1 }] });
  });
});
