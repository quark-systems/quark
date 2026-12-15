// Console: Projects and system health. Every Quark project of the org (Selah, say), as the runtime
// it lives in last reported it, with its owner; then the runtimes themselves, with their state from
// Quark Cloud's record and from the Quark Cluster right now, the health of the pieces Quark Cloud can
// see, and what needs attention. A runtime is its owner's alone: only they open its projects. Its
// owner and admins put a runtime to sleep, upgrade it and delete it.
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { Icon } from "../ui/Icon";
import { api, timed, type CloudCluster, type CloudOrg, type Fleet, type OrgMember, type OrgProject, type Usage } from "./api";
import { clusterRow, hours, matches, summary, type Filter } from "./model";
import { Button, Dot, FilterChip, StatePill, type DotStatus } from "./parts";

interface Tile { name: string; value: string; note: string; dot: DotStatus }

const FILTERS: { id: Filter; label: string }[] = [
  { id: "all", label: "All" }, { id: "running", label: "Running" }, { id: "asleep", label: "Asleep" }, { id: "attention", label: "Needs attention" },
];

/**
 * `projects`: the Projects page, the org's Quark projects and New project, which opens the Quark app's
 * new-project flow in your runtime (starting it first if you have none: one per person per org).
 * `runtimes`: the runtimes themselves with system health, for admins in Settings.
 */
export function Clusters({ org, me, myName, href, open, view = "projects" }: {
  org: CloudOrg; me: string; myName?: string; href: (id: string) => string; open: (id: string) => void; view?: "projects" | "runtimes";
}) {
  const [list, setList] = useState<CloudCluster[] | null>(null);
  const [projects, setProjects] = useState<OrgProject[] | null>(null);
  const [members, setMembers] = useState<OrgMember[]>([]);
  const [fleet, setFleet] = useState<Fleet | null>(null);
  const [usage, setUsage] = useState<Usage | null>(null);
  const [ms, setMs] = useState<number | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [filter, setFilter] = useState<Filter>("all");
  const [query, setQuery] = useState("");
  const [starting, setStarting] = useState(false);
  const [now, setNow] = useState(Date.now());
  const admin = org.role === "admin";
  const canStart = org.role !== "viewer";
  const mayChange = (owner: string | null | undefined) => admin || owner === me;

  const load = useCallback(() => {
    timed(() => api.clusters(org.id))
      .then(({ value, ms }) => { setList(value); setMs(ms); setErr(null); setNow(Date.now()); })
      .catch((e) => setErr(e instanceof Error ? e.message : String(e)));
    api.members(org.id).then(setMembers).catch(() => {});
    api.projects(org.id).then(setProjects).catch(() => setProjects([]));
    api.fleet(org.id).then(setFleet).catch(() => setFleet({ reachable: false, clusters: {} }));
    api.usage(org.id).then(setUsage).catch(() => {});
  }, [org.id]);
  useEffect(() => {
    load();
    const t = setInterval(load, 30_000);
    return () => clearInterval(t);
  }, [load]);

  const rows = useMemo(() => (list ?? []).map((c) => clusterRow(c, fleet?.clusters[c.id], members, now)), [list, fleet, members, now]);
  const shown = rows.filter((r) => matches(r, filter, query));
  const nameOf = (id: string | null) => members.find((m) => m.user.id === id)?.user.name ?? "—";
  const q = query.trim().toLowerCase();
  const shownProjects = (projects ?? []).filter((p) => !q || p.name.toLowerCase().includes(q) || (p.owner?.name ?? "").toLowerCase().includes(q));
  const count = (f: Filter) => rows.filter((r) => matches(r, f, "")).length;
  const awake = (list ?? []).filter((c) => c.status === "active").length;

  const tiles: Tile[] = [
    { name: "Quark Cloud", value: list ? "Healthy" : err ? "Not answering" : "Checking…", note: ms !== null ? `Sign-in, API and tokens · ${ms} ms` : "Sign-in, API and tokens", dot: list ? "ok" : err ? "danger" : "idle" },
    fleet === null || awake === 0
      ? { name: "Quark Cluster", value: awake === 0 ? "Nothing to ask" : "Checking…", note: "Answers for each project's runtime", dot: "idle" }
      : fleet.reachable
        ? { name: "Quark Cluster", value: "Answering", note: `Reported ${Object.values(fleet.clusters).filter((c) => c.state).length} of ${awake} projects`, dot: "ok" }
        : { name: "Quark Cluster", value: "Not answering", note: "Quark Cloud couldn't ask it", dot: "danger" },
    { name: "Database", value: list ? "Healthy" : "Checking…", note: "Quark Cloud's own records", dot: list ? "ok" : "idle" },
  ];

  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    try { await f(); load(); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); } finally { setBusy(false); }
  };
  // Your runtime in this org, which holds all your projects.
  const mine = (list ?? []).find((c) => c.created_by === me);
  const newProject = () => {
    if (mine?.status === "active") { location.assign(`/dp/${encodeURIComponent(mine.id)}/#/new`); return; }
    if (mine) { setStarting(true); return; }
    void act(async () => { await api.createCluster(org.id, `${myName ?? "Your"}'s runtime`); setStarting(true); });
  };
  // Once your runtime is up, New project goes on to it.
  useEffect(() => {
    if (starting && mine?.status === "active") location.assign(`/dp/${encodeURIComponent(mine.id)}/#/new`);
  }, [starting, mine?.status, mine?.id]);
  useEffect(() => {
    if (!starting) return;
    const t = setInterval(load, 3000);
    return () => clearInterval(t);
  }, [starting, load]);
  const remove = (id: string, n: string) => {
    if (window.confirm(`Delete ${n}? Every project in it, with its files, tasks and history, is deleted with it. This can't be undone.`)) void act(() => api.deleteCluster(org.id, id));
  };

  return (
    <>
      {view === "projects" && (
        <header className="c-head">
          <h1 className="title">Projects</h1>
          {projects && <span className="ink-3" data-testid="project-summary">{projects.length} project{projects.length === 1 ? "" : "s"}</span>}
          {canStart && (
            <div className="actions">
              <Button variant="primary" onClick={newProject} disabled={busy || starting || !list}>New project</Button>
            </div>
          )}
        </header>
      )}
      {view === "projects" && starting && mine?.status !== "active" && (
        <div className="c-note" role="status">
          {mine?.status === "failed"
            ? "Your runtime couldn't start. An admin can see why in Settings; delete it there and try New project again."
            : "Starting your runtime, which holds all your projects. It takes a minute or two; the new project opens when it's ready."}
        </div>
      )}
      {view === "runtimes" && (
        <div className="c-row" style={{ justifyContent: "space-between" }}>
          {list && <span className="ink-3" data-testid="cluster-summary">{summary(rows)}</span>}
          {admin && rows.some((r) => r.outdated) && (
            <Button disabled={busy} onClick={() => {
              const old = rows.filter((r) => r.outdated);
              if (window.confirm(`Upgrade ${old.length} runtime${old.length === 1 ? "" : "s"} to the newest image? Each goes to sleep (anything running stops) and wakes on its next use with its files and tasks.`))
                void act(() => Promise.all(old.map((r) => api.upgradeCluster(org.id, r.id))));
            }}>Upgrade all</Button>
          )}
        </div>
      )}
      {view === "runtimes" && <section aria-label="System health" className="c-tiles">
        {tiles.map((t) => (
          <div className="c-tile" key={t.name}>
            <div className="top"><Dot status={t.dot} /><span className="label">{t.name}</span></div>
            <span className="value">{t.value}</span>
            <span className="small ink-3">{t.note}</span>
          </div>
        ))}
      </section>}
      <div className="c-bar">
        <label className="c-search"><Icon name="search" size={14} /><input type="search" aria-label={view === "projects" ? "Find a project" : "Find a runtime"} placeholder={view === "projects" ? "Find a project or owner" : "Find a runtime or owner"} value={query} onChange={(e) => setQuery(e.target.value)} /></label>
        {view === "runtimes" && FILTERS.map((f) => <FilterChip key={f.id} label={f.label} count={count(f.id)} selected={filter === f.id} onClick={() => setFilter(f.id)} />)}
      </div>
      {err && <div className="c-error" role="alert">{err}</div>}
      {view === "projects" && <div className="c-table-box">
        <table className="c-table" data-testid="projects">
          <thead><tr>
            <th style={{ width: 240 }}>Project</th><th style={{ width: 150 }}>Owner</th><th style={{ width: 160 }}>Runtime</th>
            <th style={{ width: 90 }}>Repos</th><th>Updated</th><th style={{ width: 96 }} aria-label="Actions" />
          </tr></thead>
          <tbody>
            {shownProjects.map((p) => {
              const rt = rows.find((r) => r.id === p.runtime);
              return (
                <tr key={`${p.runtime}/${p.id}`} data-testid="project">
                  <td title={p.id}><span className="name">{p.name}</span>{p.status !== "ready" && <span className="ink-3"> · {p.status}</span>}</td>
                  <td className="ink-2">{p.owner?.id === me ? "You" : p.owner?.name ?? "—"}</td>
                  <td>{rt ? <StatePill state={rt.state} label={`${rt.name} · ${rt.stateLabel}`} /> : <span className="ink-3">—</span>}</td>
                  <td className="ink-2">{p.repos}</td>
                  <td className="ink-3">{when(p.updated_at)}</td>
                  <td className="actions">{p.owner?.id === me && list?.find((c) => c.id === p.runtime)?.status === "active" &&
                    <a className="qs-btn qs-btn-secondary qs-btn-sm" href={`/dp/${encodeURIComponent(p.runtime)}/#/p/${encodeURIComponent(p.id)}`}>Open</a>}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
        {projects && shownProjects.length === 0 && <div className="c-empty">{projects.length === 0 ? (canStart ? "No projects yet. Start one with New project." : "No projects yet.") : "No project matches."}</div>}
        {!projects && <div className="c-empty">Loading…</div>}
      </div>}

      {view === "runtimes" && <div className="c-table-box">
        <table className="c-table" data-testid="clusters">
          <thead><tr>
            <th style={{ width: 240 }}>Runtime</th><th style={{ width: 140 }}>State</th><th style={{ width: 150 }}>Owner</th><th>Hosts</th>
            <th style={{ width: 120 }}>Last used</th><th style={{ width: 100 }}>Version</th><th style={{ width: 130 }} title="How long its runtime was awake this month: what a project costs. Asleep is storage only.">Awake this month</th>
            <th style={{ width: 96 }} aria-label="Actions" />
          </tr></thead>
          <tbody>
            {shown.map((r, i) => (
              <tr key={r.id} className={i === 0 && r.state === "busy" ? "on" : undefined} data-testid="cluster">
                <td title={r.id}>
                  <a className="name" href={href(r.id)} onClick={(e) => { if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return; e.preventDefault(); open(r.id); }}>{r.name}</a>
                </td>
                <td><StatePill state={r.state} label={r.stateLabel} /></td>
                <td className="ink-2">{r.owner}</td>
                <td className="ink-2" title={r.hosts}>{r.hosts}</td>
                <td className="ink-3">{r.used}</td>
                <td><span className="mono-id ink-2">{r.version}</span>{r.outdated && <div className="small" style={{ color: "var(--warn)" }}>Upgrade ready</div>}</td>
                <td className="ink-2" data-testid="awake">{usage ? hours(usage.clusters[r.id]?.awake_hours) : "—"}</td>
                <td className="actions">{mayChange(list?.find((c) => c.id === r.id)?.created_by) && <Button variant="ghost" small disabled={busy} onClick={() => remove(r.id, r.name)}>Delete</Button>}</td>
              </tr>
            ))}
          </tbody>
        </table>
        {list && shown.length === 0 && <div className="c-empty">{rows.length === 0 ? "No runtimes yet. Each person's starts with their first project." : "No runtime matches."}</div>}
        {!list && !err && <div className="c-empty">Loading…</div>}
      </div>}
      {view === "runtimes" && rows.filter((r) => r.problem).map((r) => (
        <div className="c-banner" key={r.id} role="status">
          <StatePill state="failed" label={r.name} />
          <span className="ink-2">{r.problem}</span>
          {mayChange(list?.find((c) => c.id === r.id)?.created_by) && <div className="actions"><Button variant="secondary" disabled={busy} onClick={() => remove(r.id, r.name)}>Delete {r.name}</Button></div>}
        </div>
      ))}
    </>
  );
}

function when(iso: string): string {
  const t = new Date(iso);
  return Number.isNaN(t.getTime()) ? "" : t.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}
