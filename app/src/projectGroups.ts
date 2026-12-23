// Parent Projects (quark#614): a program office over team Projects, one level deep. These helpers
// read the group from the store's projects, so the Overview, Library and Settings agree.
import type { Project, ProjectLink } from "./api";

const live = (p: Project) => !p.archived_at;
const byName = (a: Project, b: Project) => a.name.localeCompare(b.name);

/** The live teams under `pid`, by name. */
export function teamsOf(projects: Record<string, Project>, pid: string): Project[] {
  return Object.values(projects).filter((p) => p.parent_id === pid && live(p)).sort(byName);
}

/** The program office `pid` is a team in, when it is in one and it is loaded. */
export function officeOf(projects: Record<string, Project>, pid: string): Project | null {
  const parent = projects[pid]?.parent_id;
  return (parent && projects[parent]) || null;
}

/**
 * The Projects `pid` can be put under: live ones that are not it and are not teams themselves.
 * None while `pid` has teams of its own, since groups are one level deep.
 */
export function officeChoices(projects: Record<string, Project>, pid: string): Project[] {
  if (teamsOf(projects, pid).length) return [];
  return Object.values(projects).filter((p) => p.id !== pid && !p.parent_id && live(p)).sort(byName);
}

/** The program office `pid` is or belongs to, with its live teams; null when it is in no group. */
export function groupOf(projects: Record<string, Project>, pid: string): { office: Project; teams: Project[] } | null {
  const office = officeOf(projects, pid) ?? projects[pid];
  if (!office) return null;
  const teams = teamsOf(projects, office.id);
  return teams.length ? { office, teams } : null;
}

/** What `pid` still waits for in other Projects and what waits for it, one entry per Project with how many issues. */
export interface Waits { on: { project: string; issues: number }[]; by: { project: string; issues: number }[] }

/** Counts `pid`'s open links by the Project at the other end, most first. */
export function waitsOf(links: ProjectLink[], pid: string): Waits {
  const count = (ids: string[]) => {
    const n = new Map<string, number>();
    for (const id of ids) n.set(id, (n.get(id) ?? 0) + 1);
    return [...n].map(([project, issues]) => ({ project, issues })).sort((a, b) => b.issues - a.issues || a.project.localeCompare(b.project));
  };
  // Several blockers for one issue are one issue waiting.
  const open = links.filter((l) => !l.resolved_at);
  const once = (keys: string[]) => [...new Set(keys)].map((k) => k.slice(0, k.indexOf("\u0000")));
  return {
    on: count(once(open.filter((l) => l.project_id === pid).map((l) => `${l.depends_on_project}\u0000${l.issue_id}`))),
    by: count(once(open.filter((l) => l.depends_on_project === pid).map((l) => `${l.project_id}\u0000${l.issue_id}`))),
  };
}
