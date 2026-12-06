// Per-repo switch (quark#373): let a repo's PRs merge into the branch they are based on, not only its
// default branch. quarkd lists the repos with their forge path, so local folders show by their git remote.
import React, { useEffect, useState } from "react";
import { api, ApiError, NotAvailable, Project, RepoMergeTarget } from "../api";
import { addProject, useStore } from "../store";
import { errText } from "../util";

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

  if (!repos) return err ? <div className="set-error" role="alert">{err}</div> : null;
  if (!repos.length) return <p className="faint">This project has no repositories.</p>;
  return (
    <div className="set-stack" data-testid="merge-targets">
      {repos.map((r) => {
        const main = r.default_branch ?? "the default branch";
        return (
          <label key={r.name} className={"standing" + (r.any_branch ? " on" : "")} data-testid="merge-targets-repo"
            title={r.path ? undefined : "No GitHub or GitLab remote, so Quark does not merge its pull requests"}>
            <input type="checkbox" checked={r.any_branch} disabled={!r.path || busy !== null} onChange={() => void toggle(r)}
              aria-label={`Merge pull requests for ${r.name} into branches other than ${main}`} />
            <span className="switch" aria-hidden />
            <span><span className="mono">{r.name}</span>{" "}
              <span className="faint">{r.path ? `merges PRs into ${r.any_branch ? "any branch" : main + " only"}` : "has no remote to merge on"}</span>
            </span>
          </label>
        );
      })}
      {err && <div className="set-error" role="alert">{err}</div>}
    </div>
  );
}
