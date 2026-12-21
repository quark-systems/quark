// Parent Projects (quark#614): a program office over team Projects, one level deep. These helpers
// read the group from the store's projects, so the Overview, Library and Settings agree.
import type { Project } from "./api";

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
