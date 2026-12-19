// Issues that wait on another project's (quark#614): which of a project's links touch one issue.
import type { ProjectLink } from "./api";

export interface IssueLinks {
  /** Issues in other projects this one waits for. */
  waits: ProjectLink[];
  /** Issues in other projects that wait for this one. */
  blocks: ProjectLink[];
  /** The Beads gates that stand for `waits`; the issue's own links leave them out. */
  gates: Set<string>;
}

export function linksFor(links: ProjectLink[], pid: string, issue: string): IssueLinks {
  const waits = links.filter((l) => l.project_id === pid && l.issue_id === issue);
  const blocks = links.filter((l) => l.depends_on_project === pid && l.depends_on_issue === issue);
  return { waits, blocks, gates: new Set(waits.flatMap((l) => (l.gate_id ? [l.gate_id] : []))) };
}

/** Whether the link still holds its issue. */
export const holding = (l: ProjectLink) => !l.resolved_at;
