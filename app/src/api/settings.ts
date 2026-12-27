// The Project dashboard's Settings tab: every per-Project switch in one read.

import { enc, req } from "./client";
import { AgentConfig, DeliveryPolicy, MergeRecheck } from "./projects";
import type { FindingSeverity } from "./pullRequests";
import type { NewSecret, ProjectSecret, ProjectSecrets } from "../secrets";

export interface GateCheck { name: string; run: string; timeout_s?: number | null }
export interface GateJourneys { start: string; url: string; dir?: string | null }
/** Holdout tests run when `enabled` and there is at least one category under `holdout/<source>/`. */
export interface HoldoutSettings { enabled: boolean; categories: string[]; timeout_s?: number | null }
/** `project.yaml`'s `verification.loop`. */
export interface ReviewLoopSettings {
  enabled: boolean; post_to_pr: boolean; draft: boolean;
  /** Failed rounds in a row before a person decides, at least 1. Absent from an older daemon. */
  max_rounds?: number;
  /** Absent from an older daemon. */
  review?: ReviewSettings;
  /** Absent from an older daemon. */
  verify?: VerifySettings;
}
/** An agent uses the running app through the repo's verification driver. */
export interface VerifySettings {
  enabled: boolean;
  /** Null: one of the project's own agents. */
  verifier?: AgentConfig | null;
}
export interface VerificationDriver { surface?: string | null; skill: string; scope: "touched" | "all"; timeout_s?: number | null }
export interface ReviewSettings {
  enabled: boolean;
  /** Null: one of the project's own agents. */
  reviewer?: AgentConfig | null;
  /** Without a `reviewer`, prefer another agent than the author. */
  cross_model: boolean;
  block_on: FindingSeverity[]; rules?: string | null;
}
export interface SourceVerification {
  source: string; checks: GateCheck[]; journeys?: GateJourneys | null; holdout: HoldoutSettings;
  /** Set when the source overrides the project's. */
  review_loop?: ReviewLoopSettings | null;
  /** Absent from an older daemon. */
  drivers?: VerificationDriver[];
}
/** `project.yaml` on the Project repo's `main`. `revision` goes back with a holdout or review loop change. */
export interface VerificationSettings {
  revision?: string | null; sources: SourceVerification[]; error?: string | null;
  /** Absent from an older daemon. */
  review_loop?: ReviewLoopSettings;
}
export interface DispatchSummary {
  /** "defaults" while the Project follows the default rules; absent from an older daemon. */
  source?: "project" | "defaults";
  rules: number; default_candidates: number; classifier?: string | null; error?: string | null }
export interface MemorySummary { entries: number; proposals_to_review: number }
/** With `auto` on, Quark compacts the coordinator (a wrap up, then `/compact`) when a turn ends with its context window `at_percent` full. */
export interface CompactionSettings { auto: boolean; at_percent: number }
export interface ProjectSettings {
  project_id: string; standing_approval: boolean;
  /** Minutes after leaving draft before standing approval may merge; absent or 0 is off. */
  merge_cooldown_minutes?: number;
  /** Login whose review or thumbs up on the current head ends the cooldown early. */
  merge_cooldown_reviewer?: string | null;
  /** Absent from an older daemon: `always`. */
  merge_recheck?: MergeRecheck;
  /** Absent from an older daemon: `CHANGELOG.md`. */
  merge_recheck_exempt?: string[];
  /** Chosen at creation; read-only for now. */
  delivery: DeliveryPolicy;
  agent_config?: AgentConfig | null;
  compaction: CompactionSettings;
  verification: VerificationSettings; dispatch: DispatchSummary; memory: MemorySummary;
}
/** A cloud account the project's owner may use: Quark assumes a role there for the project's agents. */
/** `default_region`: the AWS region agents use there unless the project chooses another. */
export interface CloudAccountChoice { id: string; name: string; account: string; provider: string; default_region?: string | null }
/** `account`: the id of the one this project's agents work in, or none. `unavailable`: the chosen one can no longer be used.
 *  `region`: the AWS region the project chose there; null uses the account's default. */
export interface ProjectCloudAccount { account: string | null; accounts: CloudAccountChoice[]; unavailable?: unknown; region?: string | null }
export interface HoldoutChange { source: string; enabled: boolean }
export interface UpdateProjectSettings {
  standing_approval?: boolean; merge_cooldown_minutes?: number; merge_cooldown_reviewer?: string | null; merge_recheck?: MergeRecheck; merge_recheck_exempt?: string[];
  holdout?: HoldoutChange[]; review_loop?: ReviewLoopSettings; revision?: string | null; compaction?: CompactionSettings;
}

export const settingsApi = {
  projectSettings: (projectId: string) => req<ProjectSettings>("GET", `/v1/projects/${enc(projectId)}/settings`),
  updateProjectSettings: (projectId: string, u: UpdateProjectSettings) =>
    req<ProjectSettings>("PATCH", `/v1/projects/${enc(projectId)}/settings`, u),
  /** Only on Quark Cloud: elsewhere the route is missing. */
  projectCloudAccount: (projectId: string) => req<ProjectCloudAccount>("GET", `/v1/projects/${enc(projectId)}/cloud-account`),
  /** The project's custom secrets and its org's rules for them. */
  projectSecrets: (projectId: string) => req<ProjectSecrets>("GET", `/v1/projects/${enc(projectId)}/secrets`),
  /** Refused with `clash`, `not_allowed`, `value_mode_not_allowed` or `host_not_allowed` (422). Without `value` on a PUT, the saved value stays. */
  setProjectSecret: (projectId: string, s: NewSecret, id?: string) =>
    id ? req<ProjectSecret>("PUT", `/v1/projects/${enc(projectId)}/secrets/${enc(id)}`, s)
      : req<ProjectSecret>("POST", `/v1/projects/${enc(projectId)}/secrets`, s),
  removeProjectSecret: (projectId: string, id: string) => req<void>("DELETE", `/v1/projects/${enc(projectId)}/secrets/${enc(id)}`),
  /** Refused with `not_allowed` (422) for an account the project's owner may not use. */
  setProjectCloudAccount: (projectId: string, account: string | null, region: string | null = null) =>
    req<ProjectCloudAccount>("PUT", `/v1/projects/${enc(projectId)}/cloud-account`, { account, region }),
};
