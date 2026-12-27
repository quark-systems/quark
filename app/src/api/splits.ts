// Splitting a project into teams where it lives (quark#614): its plan, preview, apply and undo.
import { ApiError, enc, req } from "./client";
import type { MoveCounts, PreflightCheck } from "./projects";

/** One team in a plan and what it takes. */
export interface SplitTarget {
  name: string; goal?: string | null;
  /** Its repos by name; all of the project's when absent. */
  repos?: string[] | null;
  issues?: string[];
  /** It also takes every issue with one of these labels. */
  labels?: string[];
  memories?: string[]; artifacts?: string[]; instructions?: string | null;
}
export interface SplitSpec { targets: SplitTarget[] }
export interface ProjectSplit {
  project_id: string; revision: number; state: "proposed" | "applying" | "applied"; spec: SplitSpec;
  updated_by: string; updated_at: string;
  /** The teams it makes, once it is being applied. */
  teams?: { project_id: string; name: string }[];
  /** It is being applied or undone right now. */
  running?: boolean;
}
/** An issue, memory, library file or (in a transfer) decision, and what takes it; no `target` stays in the project. */
export interface SplitItem {
  kind: "issue" | "memory" | "artifact" | "decision"; id: string; title: string; target?: string | null;
  labels?: string[]; closed?: boolean;
  /** A worker or an open pull request holds it in this project. */
  in_work?: boolean; task_id?: string | null;
  /** In a transfer: its key or slug in the other project, when its own is taken there. */
  arrives_as?: string | null;
  /** In a transfer: the other project remembers the same already. */
  known_there?: boolean;
}
export interface SplitLink {
  /** The team holding `issue`; empty when it stays. */
  target: string; issue: string; depends_on_target?: string | null; depends_on: string; kind: string;
}
export interface SplitPreview {
  targets: { name: string; dir: string; counts: MoveCounts }[];
  left_behind: MoveCounts; links?: SplitLink[]; checks?: PreflightCheck[]; items: SplitItem[];
}
export interface SplitReport { split: ProjectSplit; import: { targets: { name: string; outcome: string; detail?: string | null }[] } }
/** What undoing would leave behind in the archived teams, and the tasks that must finish first. */
export interface UndoSplitPreview {
  since: { project_id: string; name: string; tasks: number; issues: number }[];
  at_work: string[];
}

const at = (id: string) => `/v1/projects/${enc(id)}/split`;

export const splitsApi = {
  /** The project's split plan; null when it has none. */
  projectSplit: (id: string) => req<ProjectSplit>("GET", at(id))
    .catch((e) => { if (e instanceof ApiError && e.status === 404) return null; throw e; }),
  splitPreview: (id: string) => req<SplitPreview>("GET", `${at(id)}/preview`),
  /** Changes the plan at `revision`. Refused with 409 when it changed since. */
  saveSplit: (id: string, spec: SplitSpec, revision: number) => req<ProjectSplit>("PUT", at(id), { spec, revision }),
  discardSplit: (id: string) => req<void>("DELETE", at(id)),
  /** Makes the teams. Answers when they are set up, or with state `applying` when one is not yet. */
  applySplit: (id: string, revision: number) => req<SplitReport>("POST", `/v1/projects/${enc(id)}:split`, { revision }),
  undoSplitPreview: (id: string) => req<UndoSplitPreview>("GET", `${at(id)}/undo`),
  undoSplit: (id: string, discardWork: boolean) =>
    req<ProjectSplit>("POST", `/v1/projects/${enc(id)}:unsplit`, { discard_work: discardWork }),
};
