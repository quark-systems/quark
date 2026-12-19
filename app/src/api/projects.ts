// Projects and daemon health.

import { ApiError, enc, req, WAKE_HEADER } from "./client";

export interface AgentConfig {
  harness: string; model?: string | null; effort?: string | null;
  /** Account pool to run under (quark#23); absent runs under the harness's default account. */
  pool?: string | null;
}
export interface RepoSource { url: string; name?: string | null }

/** Something a move should know about: `block` stops it until fixed. */
export interface PreflightCheck { level: "warn" | "block"; code: string; target?: string | null; message: string }
export interface MoveCounts {
  issues: number; open_issues: number; memories: number; decisions: number; open_decisions: number;
  memory_proposals: number; artifacts: number; lfs_objects: number;
}
/** A move's preview: what goes, what stays, and what preflight found. */
export interface MovePreview {
  targets: { name: string; counts: MoveCounts }[];
  left_behind?: MoveCounts;
  checks?: PreflightCheck[];
}
/** Where a project moved to; while `returned_at` is empty it is frozen here. */
export interface ProjectMove {
  project_id: string; moved_to: string; moved_at: string; generation: number; returned_at?: string | null;
  /** For a move as several projects (teams and their program office): the projects it made there. */
  targets?: { project_id: string; name: string }[];
}
export interface MoveReport {
  import: { targets: { name?: string; outcome: "imported" | "present" | "pending" | "not_imported"; detail?: string | null; checks?: PreflightCheck[] }[] };
  moved?: ProjectMove | null;
}
/** One project a split makes: its name, goal and what it takes (by id, label, key or path). */
export interface SplitTarget {
  name: string; goal?: string | null; repos?: string[] | null; issues?: string[]; labels?: string[];
  memories?: string[]; artifacts?: string[]; instructions?: string | null;
}
/** How a project splits: its targets, and the one the others belong to (the program office). */
export interface SplitSpec { targets: SplitTarget[]; parent?: string | null }
/** The split a project's plan makes (its workspace's export/teams/), as a move takes it. */
export interface SplitPlan { dir: string; spec: SplitSpec; shared_memories: number; shared_artifacts: number; lenient: string[] }
export type DispatchPreset = "defaults" | "single" | "light_trivial";
export type DeliveryPolicy = "gated" | "direct";
export type ProjectStatus = "provisioning" | "ready" | "failed";

/** `issue_id` in `project_id` waits for `depends_on_issue` in `depends_on_project` (quark#614). */
export interface ProjectLink {
  project_id: string; issue_id: string; depends_on_project: string; depends_on_issue: string;
  kind: string; created_at: string;
  /** The Beads gate that holds the waiting issue out of the ready list. */
  gate_id?: string | null;
  /** When the blocker closed. */
  resolved_at?: string | null;
  issue_title?: string | null; depends_on_title?: string | null;
}
export interface Project {
  id: string; name: string; goal?: string | null; workspace_path?: string | null;
  created_at: string; updated_at: string;
  // From the J2 work (quark#10); absent on older daemons.
  status?: ProjectStatus; status_detail?: string | null; repos?: RepoSource[];
  agent_config?: AgentConfig | null; dispatch_preset?: DispatchPreset | null; delivery?: DeliveryPolicy | null;
  /** PR center: merge this Project's green PRs without asking (the engine's yolo posture). */
  standing_approval?: boolean | null;
  /** Repos whose PRs may merge into branches other than their default (quark#373); absent on older daemons. */
  merge_targets?: MergeTargets | null;
  /** When it was archived: its agents are stopped and it is hidden until unarchived. */
  archived_at?: string | null;
  /** Hidden from the lists until the app menu reveals it; its agents keep running. */
  hidden?: boolean | null;
  /** The glyph the app shows it with (see ui/projectIcons); absent is the default. */
  icon?: string | null;
  /** The colour that glyph is drawn in; absent is the default. */
  icon_color?: string | null;
  /** The Project this one belongs to, such as a program office over team Projects. */
  parent_id?: string | null;
}

/** Repos, by forge path (`owner/repo`), whose PRs may merge into any branch, not only the default (quark#373). */
export interface MergeTargets { any_branch?: string[] }
/** One of a project's repos as its merge settings show it. */
export interface RepoMergeTarget {
  name: string;
  /** `owner/repo`, from its URL or a local folder's git remote; null when it has no forge remote. */
  path?: string | null;
  default_branch?: string | null;
  any_branch: boolean;
}

export interface CreateProject {
  name: string; goal?: string | null; workspace_path?: string | null;
  repos?: RepoSource[]; agent_config?: AgentConfig; dispatch_preset?: DispatchPreset; delivery?: DeliveryPolicy;
}
export interface Capabilities {
  keychain: boolean;
  sandbox: boolean;
  updates: boolean;
  hosts: boolean;
  import: boolean;
  editor_url_template?: string | null;
  /** Whether /v1/shells (the terminal drawer) is served; a Quark Cluster core has none. */
  shells?: boolean;
  /** Whether Project folders are on the daemon's own machine, so local apps may open them. */
  local_paths?: boolean;
  /** Where keys and tokens are kept. */
  secrets?: "keychain" | "managed" | "none";
}

export interface Health {
  status: string; version: string; engine: string; last_seq: number;
  /** The full version (`0.5.0+51.gdefcd16d17d2` after a release); missing on daemons before it existed. */
  build?: string;
  /** The commit quarkd was made from, when known. */
  commit?: string;
  /** The `/v1` contract version; daemons from before it existed speak 1. */
  api_version?: number;
  /** The oldest contract it still serves; daemons from before it existed serve only 1. */
  api_min?: number;
  /** Optional capabilities (quark_systems::FEATURES); missing on daemons before 0.1.1. */
  features?: string[];
  /** Unique daemon instance id; changes when the workspace behind an origin switches or daemon restarts. */
  instance_id?: string;
  /** Whether quarkd is serving behind a hosted listener. */
  hosted?: boolean;
  /** Feature capabilities advertised by the daemon. */
  capabilities?: Capabilities;
}

export const projectsApi = {
  /** Saves a file pasted or dropped into a prompt box where the Project's agents can read it. */
  attach: (pid: string, file: Blob, name: string) =>
    req<Attachment>("POST", `/v1/projects/${enc(pid)}/attachments?name=${enc(name)}`, file),
  /** A Project's accountable owner on a Quark Cluster; null when it has none. */
  projectOwner: (id: string) => req<{ user_id: string; name: string }>("GET", `/v1/projects/${enc(id)}/owner`)
    .catch((e) => { if (e instanceof ApiError && e.status === 404) return null; throw e; }),
  forgeRepositories: (refresh = false) => req<ForgeRepository[]>("GET", `/v1/forge/repositories${refresh ? "?refresh=true" : ""}`),
  health: (opts?: { wake?: boolean }) =>
    req<Health>("GET", "/v1/health", undefined, false, opts?.wake ? { [WAKE_HEADER]: "1" } : undefined),
  /** Every project, archived ones too; screens hide those with `archived_at`. */
  projects: () => req<Project[]>("GET", "/v1/projects?include_archived=true"),
  project: (id: string) => req<Project>("GET", `/v1/projects/${enc(id)}`),
  createProject: (p: CreateProject) => req<Project>("POST", "/v1/projects", p),
  /** Sets a failed project up again. Answers the project, now `provisioning`. */
  provision: (id: string) => req<Project>("POST", `/v1/projects/${enc(id)}:provision`),
  /** What moving the project would take, and what preflight found; writes nothing. */
  movePreview: (id: string, split?: SplitSpec | null) => split
    ? req<MovePreview>("POST", `/v1/projects/${enc(id)}/export?dry_run=true`, split)
    : req<MovePreview>("GET", `/v1/projects/${enc(id)}/export?dry_run=true`),
  /** The split the project's plan makes; null when it has no plan. */
  splitPlan: (id: string) => req<SplitPlan>("GET", `/v1/projects/${enc(id)}/split-plan`)
    .catch((e) => { if (e instanceof ApiError && e.status === 404) return null; throw e; }),
  /** The project's latest move; null when it never moved. */
  projectMove: (id: string) => req<ProjectMove>("GET", `/v1/projects/${enc(id)}/move`)
    .catch((e) => { if (e instanceof ApiError && e.status === 404) return null; throw e; }),
  /** Moves the project to another Quark (`to`, with a short-lived `token` for it) and freezes it here. */
  moveProject: (id: string, to: string, token: string, split?: SplitSpec | null) =>
    req<MoveReport>("POST", `/v1/projects/${enc(id)}:move`, split ? { to, token, split } : { to, token }),
  /** Undoes a move: archives the copy there and brings the project back here. */
  unmoveProject: (id: string, token: string) =>
    req<ProjectMove>("POST", `/v1/projects/${enc(id)}:unmove`, { token }),
  /** Move back: archives the copy there, brings its latest state here and runs the project here again. */
  returnProject: (id: string, token: string) =>
    req<{ import: MoveReport["import"]; moved: ProjectMove }>("POST", `/v1/projects/${enc(id)}:return`, { token }),
  /** Puts the project under a parent (a program office), or takes it out with null. */
  setProjectParent: (id: string, parentId: string | null) =>
    req<Project>("PUT", `/v1/projects/${enc(id)}/parent`, { parent_id: parentId }),
  /** Issues here that wait on another project's, and issues there that wait on this one's. */
  projectLinks: (id: string) => req<ProjectLink[]>("GET", `/v1/projects/${enc(id)}/links`),
  /** Makes an issue here wait for an open issue in another project. */
  addProjectLink: (id: string, link: { issue_id: string; depends_on_project: string; depends_on_issue: string }) =>
    req<ProjectLink>("POST", `/v1/projects/${enc(id)}/links`, link),
  /** Stops an issue here waiting for one in another project. */
  removeProjectLink: (id: string, l: { issue_id: string; depends_on_project: string; depends_on_issue: string }) =>
    req<void>("DELETE", `/v1/projects/${enc(id)}/links?issue_id=${enc(l.issue_id)}&depends_on_project=${enc(l.depends_on_project)}&depends_on_issue=${enc(l.depends_on_issue)}`),
  /** The projects under this one, oldest first. */
  projectChildren: (id: string) => req<Project[]>("GET", `/v1/projects/${enc(id)}/children`),
  archiveProject: (id: string) => req<Project>("POST", `/v1/projects/${enc(id)}:archive`),
  unarchiveProject: (id: string) => req<Project>("POST", `/v1/projects/${enc(id)}:unarchive`),
  /** Deletes the project and what Quark keeps for it; `confirmName` must be its name. */
  deleteProject: (id: string, confirmName: string) =>
    req<void>("DELETE", `/v1/projects/${enc(id)}`, { confirm_name: confirmName }),
  setStandingApproval: (projectId: string, on: boolean) =>
    req<Project>("PATCH", `/v1/projects/${enc(projectId)}`, { standing_approval: on }),
  /** The project's repos with their forge path and whether their PRs may merge into any branch. */
  mergeTargets: (projectId: string) => req<RepoMergeTarget[]>("GET", `/v1/projects/${enc(projectId)}/merge-targets`),
  /** Sets which repos merge into any branch. Refused with `targets_in_use` when one turned off has open PRs into other branches. */
  setMergeTargets: (projectId: string, merge_targets: MergeTargets) =>
    req<Project>("PATCH", `/v1/projects/${enc(projectId)}`, { merge_targets }),
  setProjectHidden: (projectId: string, hidden: boolean) =>
    req<Project>("PATCH", `/v1/projects/${enc(projectId)}`, { hidden }),
  /** Sets the project's glyph and/or its colour; an empty string clears one to the default. */
  setProjectIcon: (projectId: string, patch: { icon?: string; icon_color?: string }) =>
    req<Project>("PATCH", `/v1/projects/${enc(projectId)}`, patch),
  /** Renames the project. Only what you read changes: everything else is keyed by its id. */
  renameProject: (projectId: string, name: string) =>
    req<Project>("PATCH", `/v1/projects/${enc(projectId)}`, { name }),
  /** Adds a repo or local folder to the project and clones it into its workspace. Answers the project. */
  addProjectRepo: (projectId: string, repo: RepoSource) =>
    req<Project>("POST", `/v1/projects/${enc(projectId)}/repos`, repo),
  /** Takes a repo out of the project; its clone is kept aside. Refused with `unlanded_work` while work in it is on no remote. */
  removeProjectRepo: (projectId: string, name: string) =>
    req<Project>("DELETE", `/v1/projects/${enc(projectId)}/repos/${enc(name)}`),
};

/** A GitHub repository the daemon's `gh` account can reach. */
export interface ForgeRepository {
  full_name: string; private: boolean; archived: boolean; description?: string | null;
  pushed_at?: string | null; ssh_url: string; clone_url: string;
}

/** A file saved by `POST /v1/projects/{id}/attachments`; `path` is on the daemon's machine. */
export interface Attachment { path: string; name: string; bytes: number }
