// What the filters know about each setting: whether it differs from what a new project starts with
// ("Changed"), and whether something about it needs a look ("Needs attention"), read from what the
// page loaded. A setting that has not loaded yet is neither.
import type { Project, ProjectAutomation, ProjectCloudAccount, ProjectPersona, ProjectSettings, ReviewSettings } from "../../api";
import type { SettingState } from "./registry";

export const DEFAULT_COMPACTION = { auto: true, at_percent: 70 };
export const DEFAULT_DIGEST_SECS = 3600;
export const DEFAULT_MAX_ROUNDS = 3;

/** Whether a project's review differs from Quark's: on, by another agent, failing on blocking findings. */
function reviewChanged(r?: ReviewSettings): boolean {
  return !!r && (!r.enabled || !!r.reviewer || !r.cross_model || !!r.rules || r.block_on.join() !== "blocking");
}

export function settingStates(project: Project, s: ProjectSettings | null, a: ProjectAutomation | null, persona: ProjectPersona | null): Record<string, SettingState> {
  const out: Record<string, SettingState> = {};
  const set = (id: string, st: SettingState) => { out[id] = { ...out[id], ...st }; };
  if (project.icon || project.icon_color) set("icon", { changed: true });
  if (persona?.project_override) set("persona", { changed: true });
  if (project.standing_approval) set("merge-when-green", { changed: true });
  if (project.merge_recheck === "same_files" || (project.merge_recheck_exempt?.length && project.merge_recheck_exempt.join() !== "CHANGELOG.md"))
    set("recheck-before-merge", { changed: true });
  if (project.merge_targets?.any_branch?.length) set("merge-targets", { changed: true });
  if (project.hidden) set("hide", { changed: true });
  if (project.archived_at) set("archive", { changed: true });
  if (s) {
    const c = s.compaction;
    if (c && (c.auto !== DEFAULT_COMPACTION.auto || c.at_percent !== DEFAULT_COMPACTION.at_percent)) set("compaction", { changed: true });
    if (s.dispatch.source === "project") set("dispatch-rules", { changed: true });
    if (s.dispatch.error) set("dispatch-rules", { attention: s.dispatch.error });
    if (s.verification.error) set("gates", { attention: s.verification.error });
    const loop = s.verification.review_loop;
    const sources = s.verification.sources;
    if (loop && (loop.enabled || !loop.post_to_pr || !loop.draft || (loop.max_rounds ?? DEFAULT_MAX_ROUNDS) !== DEFAULT_MAX_ROUNDS || reviewChanged(loop.review) || (!!loop.verify && (!loop.verify.enabled || !!loop.verify.verifier)))) set("review-loop", { changed: true });
    if (loop?.enabled && !loop.review?.enabled && sources.length && !sources.some((v) => v.checks.length || v.journeys || v.holdout.categories.length))
      set("review-loop", { attention: "On, but no agent reviews and no source declares checks, journeys or holdout tests to run" });
    if (sources.some((v) => !v.holdout.enabled)) set("holdout", { changed: true });
    const empty = sources.filter((v) => v.holdout.enabled && v.holdout.categories.length === 0).map((v) => v.source);
    if (empty.length) set("holdout", { attention: `On with no tests under holdout/ for ${empty.join(", ")}` });
  }
  if (a) {
    if (a.away.digest_secs !== DEFAULT_DIGEST_SECS || a.away.routes.some((r) => r.overridden)) set("away", { changed: true });
    if (a.rules.length) set("trigger-rules", { changed: true });
  }
  return out;
}

/** Whether the Cloud account setting has anything to show: an account to pick, or one already picked. */
export const hasCloudChoice = (c: ProjectCloudAccount) => c.accounts.length > 0 || !!c.account;
/** The chosen account can no longer be used: the org removed it, or the project's owner may not use it any more. */
export const cloudAccountLost = (c: ProjectCloudAccount) => !!c.account && (!!c.unavailable || !c.accounts.some((a) => a.id === c.account));

export function cloudAccountState(c: ProjectCloudAccount | null): Record<string, SettingState> {
  if (!c?.account) return {};
  return { "cloud-account": { changed: true, ...(cloudAccountLost(c) ? { attention: "This project's cloud account can no longer be used" } : {}) } };
}
