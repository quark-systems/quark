// Per-repo switch (quark#373): let a repo's PRs merge into the branch they are based on, not only its
// default branch. quarkd lists the repos with their forge path, so local folders show by their git remote.
import React, { useEffect, useState } from "react";
import { api, ApiError, NotAvailable, Project, RepoMergeTarget } from "../api";
import { addProject, useStore } from "../store";
import { errText } from "../util";
import { FormError, Toggle } from "../ui";

export function MergeTargets({ project }: { project: Project }) {
  const connected = useStore((s) => s.connected);
  const [repos, setRepos] = useState<RepoMergeTarget[] | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const load = () => api.mergeTargets(project.id).then(setRepos)
    .catch((e) => setErr(e instanceof NotAvailable ? "Not available from this daemon yet" : errText(e)));
  // Reload when the repos or the switches change, here or elsewhere.
  useEffect(() => { void load(); }, [project.id, connected, JSON.stringify(project.repos), JSON.stringify(project.merge_targets)]);

  const toggle = async (r: RepoMergeTarget) => {
    if (!r.path || !repos) return;
    setBusy(r.path); setErr(null);
    const on = new Set(project.merge_targets?.any_branch ?? []);
    if (r.any_branch) on.delete(r.path); else on.add(r.path);
    try {
      const p = await api.setMergeTargets(project.id, { any_branch: [...on].sort() });
      addProject(p && typeof p === "object" ? { ...project, ...p } : project);
      setRepos(repos.map((x) => (x.path === r.path ? { ...x, any_branch: !r.any_branch } : x)));
    } catch (e) {
      setErr(e instanceof ApiError && e.code === "targets_in_use" ? e.message : errText(e));
    } finally { setBusy(null); }
  };

  if (!repos) return err ? <FormError>{err}</FormError> : null;
  if (!repos.length) return <p className="m-0 font-sans text-s text-dim">This project has no repositories.</p>;
  return (
    <div className="flex flex-col gap-2" data-testid="merge-targets">
      {repos.map((r) => {
        const main = r.default_branch ?? "the default branch";
        return (
          <div key={r.name} className="flex items-center gap-2.5 font-sans text-control" data-testid="merge-targets-repo"
            data-on={r.any_branch || undefined}
            title={r.path ? undefined : "No GitHub or GitLab remote, so Quark does not merge its pull requests"}>
            <Toggle checked={r.any_branch} disabled={!r.path || busy !== null} onCheckedChange={() => void toggle(r)}
              label={`Merge pull requests for ${r.name} into branches other than ${main}`} />
            <span className="font-mono text-fg">{r.name}</span>{" "}
            <span className="text-dim">{r.path ? `merges PRs into ${r.any_branch ? "any branch" : main + " only"}` : "has no remote to merge on"}</span>
          </div>
        );
      })}
      {err && <FormError>{err}</FormError>}
    </div>
  );
}
