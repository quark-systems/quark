// Per-repo merge targets (quark#373): the branches besides the default branch that a project's PRs may
// merge into, the branch new tasks start from, and auto-merge per branch over the project's standing approval.
import React, { useEffect, useState } from "react";
import { api, ApiError, MergeTargets as Targets, Project, RepoMergeTargets } from "../api";
import { addProject } from "../store";
import { errText } from "../util";
import { Button, Select, TextInput } from "../ui";

/** `owner/repo` of a clone URL, or null for a local folder. Mirrors quarkd's provision::forge_path. */
export function forgePath(url: string): string | null {
  const u = url.trim().replace(/\/+$/, "");
  let rest: string | undefined;
  if (u.includes("://")) rest = u.split("://")[1].split("/").slice(1).join("/");
  else if (!u.startsWith("/") && !u.startsWith(".") && u.includes(":")) rest = u.slice(u.indexOf(":") + 1);
  if (!rest) return null;
  const path = rest.replace(/\.git$/, "").replace(/^\/+|\/+$/g, "");
  const parts = path.split("/");
  return parts.length >= 2 && parts.every((p) => p) ? path : null;
}

const branches = (text: string) => [...new Set(text.split(/[\s,]+/).map((b) => b.trim()).filter(Boolean))];

type Draft = { targets: string; default: string; auto: Record<string, string> };

const draftOf = (r?: RepoMergeTargets): Draft => ({
  targets: (r?.allowed ?? []).join(", "),
  default: r?.default ?? "",
  auto: Object.fromEntries(Object.entries(r?.standing_approval ?? {}).map(([b, on]) => [b, on ? "on" : "off"])),
});

function repoOf(d: Draft): RepoMergeTargets | null {
  const allowed = branches(d.targets);
  const standing_approval: Record<string, boolean> = {};
  for (const b of allowed) if (d.auto[b] === "on" || d.auto[b] === "off") standing_approval[b] = d.auto[b] === "on";
  const def = d.default && allowed.includes(d.default) ? d.default : null;
  if (!allowed.length && !def) return null;
  return { allowed, ...(def ? { default: def } : {}), ...(Object.keys(standing_approval).length ? { standing_approval } : {}) };
}

export function MergeTargets({ project }: { project: Project }) {
  const repos = (project.repos ?? []).map((r) => forgePath(r.url)).filter((p): p is string => !!p);
  const saved = project.merge_targets ?? {};
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const key = JSON.stringify(saved);
  useEffect(() => {
    setDrafts(Object.fromEntries(repos.map((r) => [r, draftOf(saved.repos?.[r])])));
  }, [key, repos.join("\n")]);

  if (!repos.length) return <p className="faint">No repository of this project is on a forge.</p>;

  const next = (): Targets => {
    const out: Targets = { ...saved, repos: { ...(saved.repos ?? {}) } };
    for (const r of repos) {
      const t = drafts[r] && repoOf(drafts[r]);
      if (t) out.repos![r] = t; else delete out.repos![r];
    }
    if (!Object.keys(out.repos!).length) delete out.repos;
    return out;
  };
  const changed = JSON.stringify(next()) !== JSON.stringify(saved);
  const save = async () => {
    setBusy(true); setErr(null);
    try {
      const p = await api.setMergeTargets(project.id, next());
      addProject(p && typeof p === "object" ? { ...project, ...p } : project);
    } catch (e) {
      setErr(e instanceof ApiError && e.code === "targets_in_use" ? e.message : errText(e));
    } finally { setBusy(false); }
  };
  const set = (r: string, patch: Partial<Draft>) => setDrafts((d) => ({ ...d, [r]: { ...d[r], ...patch } }));

  return (
    <div className="set-stack" data-testid="merge-targets">
      {repos.map((r) => {
        const d = drafts[r] ?? draftOf();
        const listed = branches(d.targets);
        return (
          <div key={r} className="set-source" data-testid="merge-targets-repo">
            <div className="set-source-name mono">{r}</div>
            <div className="mt-grid">
              <span className="faint">Targets</span>
              <TextInput mono value={d.targets} disabled={busy} placeholder="integration/my-work, release/1.x"
                aria-label={`Merge targets for ${r} besides its default branch`} data-testid="merge-targets-branches"
                onChange={(e) => set(r, { targets: e.target.value })} />
              <span className="faint">New work starts from</span>
              <Select value={listed.includes(d.default) ? d.default : ""} disabled={busy} onValueChange={(v) => set(r, { default: v })}
                aria-label={`Branch new tasks in ${r} start from`}>
                <option value="">Default branch</option>
                {listed.map((b) => <option key={b} value={b}>{b}</option>)}
              </Select>
              {listed.map((b) => (
                <React.Fragment key={b}>
                  <span className="faint">Into <span className="mono">{b}</span></span>
                  <Select value={d.auto[b] ?? ""} disabled={busy} onValueChange={(v) => set(r, { auto: { ...d.auto, [b]: v } })}
                    aria-label={`Merging green PRs into ${b}`}>
                    <option value="">As the project's standing approval</option>
                    <option value="on">Merge green PRs automatically</option>
                    <option value="off">Ask before merging</option>
                  </Select>
                </React.Fragment>
              ))}
            </div>
          </div>
        );
      })}
      {changed && <Button disabled={busy} onClick={() => void save()} data-testid="merge-targets-save">Save merge targets</Button>}
      {err && <div className="set-error" role="alert">{err}</div>}
    </div>
  );
}
