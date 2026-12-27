// What the left list shows, as pure data: each project with its coordinator row and the
// workers under it, so the rules are testable without rendering.
import type { Decision, Project, Task } from "../api";
import { isActive, stateMeta } from "../util";
import { taskTone, Tone } from "../ui/tone";

export interface WorkerRowData { id: string; title: string; sub: string; tone: Tone; needsYou: boolean }
export interface ProjectGroup {
  project: Project;
  /** Open decisions in this project: the coordinator row's needs-you count. */
  waiting: number;
  /** The coordinator row's second line. */
  coordSub: string;
  workers: WorkerRowData[];
  /** A program office's teams that are in the list, by name; they show under it. */
  teams: ProjectGroup[];
  /** For a team, its program office's name, said when the team is listed apart from its office. */
  office?: string;
}

const plural = (n: number, one: string, many = one + "s") => `${n} ${n === 1 ? one : many}`;

/** How long a failed worker stays in the list for you to look at. */
export const FAILED_SHOWN_MS = 3 * 86400_000;

/** Whether a worker has a row: unfinished, or failed or cancelled recently. Done work leaves the list. */
export function listed(t: Task, now: number): boolean {
  const ended = t.state === "failed" || t.state === "cancelled";
  return isActive(t.state) || (ended && now - Date.parse(t.updated_at) < FAILED_SHOWN_MS);
}

/** Ids of archived projects, which the left list, home and attention queue leave out. */
export function archivedIds(projects: Record<string, Project>): Set<string> {
  return new Set(Object.values(projects).filter((p) => p.archived_at).map((p) => p.id));
}

/** Ids of hidden projects: their Settings turned "Hide this project" on. */
export function hiddenIds(projects: Record<string, Project>): Set<string> {
  return new Set(Object.values(projects).filter((p) => p.hidden).map((p) => p.id));
}

/** Ids the left list, home, attention queue and palette leave out: archived projects always,
 *  hidden ones until the app menu reveals them. */
export function unlistedIds(projects: Record<string, Project>, showHidden = false): Set<string> {
  const out = archivedIds(projects);
  if (!showHidden) for (const id of hiddenIds(projects)) out.add(id);
  return out;
}

/** The projects a list shows: hidden ones only while revealed. Archived ones are left to each
 *  screen, which shows them under its own control. */
export function visibleProjects(projects: Record<string, Project>, showHidden: boolean): Record<string, Project> {
  if (showHidden) return projects;
  const out: Record<string, Project> = {};
  for (const [id, p] of Object.entries(projects)) if (!p.hidden) out[id] = p;
  return out;
}

/** Projects by name, each with its listed workers, newest activity first. Archived projects are left out. */
export function leftListGroups(projects: Record<string, Project>, tasks: Record<string, Task>, decisions: Record<string, Decision>, now = Date.now()): ProjectGroup[] {
  const byProject: Record<string, Task[]> = {};
  for (const t of Object.values(tasks)) if (listed(t, now)) (byProject[t.project_id] ??= []).push(t);
  const waitingBy: Record<string, number> = {};
  for (const d of Object.values(decisions)) if (d.state === "open") waitingBy[d.project_id] = (waitingBy[d.project_id] ?? 0) + 1;

  const groups = Object.values(projects).filter((p) => !p.archived_at).sort((a, b) => a.name.localeCompare(b.name)).map((p): ProjectGroup => {
    const ws = (byProject[p.id] ?? []).sort((a, b) => b.updated_at.localeCompare(a.updated_at));
    const waiting = waitingBy[p.id] ?? 0;
    // Count only unfinished workers: failed and cancelled ones keep a row for a while but aren't working.
    const working = ws.filter((t) => isActive(t.state)).length;
    const parts = [waiting ? plural(waiting, "decision") : null, working ? plural(working, "worker") : null].filter(Boolean);
    return {
      project: p,
      waiting,
      coordSub: p.status && p.status !== "ready" ? (p.status === "failed" ? "Setup failed" : "Setting up") : parts.length ? parts.join(" · ") : "Nothing waiting",
      workers: ws.map((t) => {
        const tone = taskTone(t.state);
        return { id: t.id, title: t.title, sub: t.state_note || stateMeta(t.state).label, tone, needsYou: tone === "needs-you" };
      }),
      teams: [],
      office: (p.parent_id && projects[p.parent_id]?.name) || undefined,
    };
  });
  const byId = new Map(groups.map((g) => [g.project.id, g]));
  for (const g of groups) if (g.project.parent_id) byId.get(g.project.parent_id)?.teams.push(g);
  return groups;
}

/** `groups` without the teams whose program office is among them, since they show under it. */
export function topLevel(groups: ProjectGroup[]): ProjectGroup[] {
  const ids = new Set(groups.map((g) => g.project.id));
  return groups.filter((g) => !g.project.parent_id || !ids.has(g.project.parent_id));
}
