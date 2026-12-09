// What the filters know about each setting: whether it differs from what a new project starts with
// ("Changed"), and whether something about it needs a look ("Needs attention"), read from what the
// page loaded. A setting that has not loaded yet is neither.
import type { Project, ProjectAutomation, ProjectPersona, ProjectSettings } from "../../api";
import type { SettingState } from "./registry";

export const DEFAULT_COMPACTION = { auto: true, at_percent: 70 };
export const DEFAULT_DIGEST_SECS = 3600;

export function settingStates(project: Project, s: ProjectSettings | null, a: ProjectAutomation | null, persona: ProjectPersona | null): Record<string, SettingState> {
  const out: Record<string, SettingState> = {};
  const set = (id: string, st: SettingState) => { out[id] = { ...out[id], ...st }; };
  if (project.icon || project.icon_color) set("icon", { changed: true });
  if (persona?.project_override) set("persona", { changed: true });
  if (project.standing_approval) set("merge-when-green", { changed: true });
  if (project.merge_targets?.any_branch?.length) set("merge-targets", { changed: true });
  if (project.hidden) set("hide", { changed: true });
  if (project.archived_at) set("archive", { changed: true });
  if (s) {
    const c = s.compaction;
    if (c && (c.auto !== DEFAULT_COMPACTION.auto || c.at_percent !== DEFAULT_COMPACTION.at_percent)) set("compaction", { changed: true });
    if (s.dispatch.source === "project") set("dispatch-rules", { changed: true });
    if (s.dispatch.error) set("dispatch-rules", { attention: s.dispatch.error });
    if (s.verification.error) set("gates", { attention: s.verification.error });
    const sources = s.verification.sources;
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
