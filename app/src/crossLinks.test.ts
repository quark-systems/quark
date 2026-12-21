import { describe, expect, it } from "vitest";
import type { ProjectLink } from "./api";
import { holding, linksFor } from "./crossLinks";

const link = (extra: Partial<ProjectLink>): ProjectLink => ({
  project_id: "lake", issue_id: "l-1", depends_on_project: "engine", depends_on_issue: "e-1",
  kind: "blocks", created_at: "2026-12-19T00:00:00Z", ...extra,
});

describe("cross-project links", () => {
  const links = [
    link({ gate_id: "l-g1" }),
    link({ depends_on_issue: "e-2", resolved_at: "2026-12-19T01:00:00Z", gate_id: "l-g2" }),
    link({ project_id: "engine", issue_id: "e-9", depends_on_project: "lake", depends_on_issue: "l-1" }),
    link({ issue_id: "l-2" }),
  ];

  it("splits an issue's links into what it waits for and what waits for it", () => {
    const l = linksFor(links, "lake", "l-1");
    expect(l.waits.map((x) => x.depends_on_issue)).toEqual(["e-1", "e-2"]);
    expect(l.blocks.map((x) => x.issue_id)).toEqual(["e-9"]);
    expect([...l.gates]).toEqual(["l-g1", "l-g2"]);
    expect(l.waits.filter(holding).length).toBe(1);
  });

  it("finds nothing for an issue without links", () => {
    const l = linksFor(links, "lake", "l-3");
    expect(l.waits).toEqual([]);
    expect(l.blocks).toEqual([]);
  });
});
