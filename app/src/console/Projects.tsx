// Console: Projects. Which projects exist and how they are doing. A member sees their own; admins
// and owners see every project in the org, but open only their own: a project is private to its
// owner. A row opens a drawer with what is known about the project. The word "runtime" is not
// used here; a project that can't run points to Usage.
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { Badge, Banner, Button, ButtonLink, Drawer, EmptyState, Facts, FilterChip, PersonMark, QuarkLoader, StatePill, type PillState } from "../ui";
import { api, ownerId, type CloudCluster, type CloudOrg, type CloudUser, type Fleet, type OrgMember, type OrgProject, type Usage } from "./api";
import { Table, Td, PageHead, lastActive } from "./kit";
import { clusterRow, hours, type ClusterRow } from "./model";
import { quarkHref, useOpenQuark } from "./runtime";

type Filter = "all" | "yours" | "attention";

/** What the server may say a project is doing, once it reports it. */
type Activity = "working" | "needs_you" | "idle";

export interface ProjectState { state: PillState; label: string; attention: boolean; problem?: string }

/**
 * A project's state in one word. What stops it from running comes first (its runtime can't wake or
 * didn't start), then asleep, then what it is doing when Quark Cloud knows, else that it is running.
 */
export function projectState(p: { status: string; activity?: string | null }, rt: ClusterRow | undefined): ProjectState {
  if (rt?.filter === "attention") return { state: "failed", label: rt.stateLabel, attention: true, problem: rt.problem };
  if (p.status !== "ready") return { state: "queued", label: p.status.charAt(0).toUpperCase() + p.status.slice(1), attention: false };
  if (rt?.stateLabel === "Asleep") return { state: "idle", label: "Asleep", attention: false };
  if (rt?.stateLabel === "Starting" || rt?.stateLabel === "Waking") return { state: "queued", label: rt.stateLabel, attention: false };
  const a = p.activity as Activity | null | undefined;
  if (a === "needs_you") return { state: "needs", label: "Needs you", attention: true };
  if (a === "working") return { state: "busy", label: "Working", attention: false };
  if (a === "idle") return { state: "idle", label: "Idle", attention: false };
  return rt ? { state: rt.state, label: rt.stateLabel, attention: false } : { state: "idle", label: "Unknown", attention: false };
}

interface Row { p: OrgProject & { activity?: string | null; last_active?: string | null; created_at?: string | null; agents?: string[]; repositories?: string[] }; key: string; owner: CloudUser | null; mine: boolean; rt?: ClusterRow; st: ProjectState }

export function Projects({ org, user, usageHref }: { org: CloudOrg; user: CloudUser; usageHref: (runtime: string) => string }) {
  const admin = org.role === "admin";
  const [data, setData] = useState<{ projects: OrgProject[]; runtimes: CloudCluster[]; members: OrgMember[]; fleet: Fleet | null; usage: Usage | null } | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [filter, setFilter] = useState<Filter>("all");
  const [open, setOpen] = useState<string | null>(() => new URLSearchParams(location.search).get("project"));
  const quark = useOpenQuark(org, user);

  const load = useCallback(async () => {
    try {
      const quiet = <T,>(p: Promise<T>, d: T) => p.catch(() => d);
      const [projects, runtimes, members, fleet, usage] = await Promise.all([
        api.projects(org.id), api.clusters(org.id), quiet(api.members(org.id), []), quiet(api.fleet(org.id), null), admin ? quiet(api.usage(org.id), null) : null,
      ]);
      setData({ projects, runtimes, members, fleet, usage }); setErr(null);
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
  }, [org.id, admin]);
  useEffect(() => {
    void load();
    const t = setInterval(() => void load(), 30_000);
    return () => clearInterval(t);
  }, [load]);

  // The open drawer is part of the address (?project=), so it can be linked and survives a reload.
  const show = (key: string | null) => {
    setOpen(key);
    const q = new URLSearchParams(location.search);
    if (key) q.set("project", key); else q.delete("project");
    history.replaceState(null, "", `${location.pathname}${q.size ? `?${q}` : ""}`);
  };

  const rows = useMemo<Row[]>(() => {
    if (!data) return [];
    const rts = data.runtimes.map((c) => clusterRow(c, data.fleet?.clusters[c.id], data.members));
    return data.projects
      // A member is shown only their own, whatever an older Quark Cloud sends.
      .filter((p) => admin || ownerId(p) === user.id)
      .map((p) => {
        const id = ownerId(p);
        const owner = (typeof p.owner === "object" && p.owner ? (p.owner as unknown as CloudUser) : data.members.find((m) => m.user.id === id)?.user) ?? null;
        const rt = rts.find((r) => r.id === p.runtime);
        return { p, key: `${p.runtime}/${p.id}`, owner, mine: id === user.id, rt, st: projectState(p, rt) };
      });
  }, [data, admin, user.id]);

  if (!data) {
    return err ? <Banner tone="danger" title="Projects didn't load." action={<Button onClick={() => void load()}>Try again</Button>}>{err}</Banner>
      : <div className="grid flex-1 place-items-center"><QuarkLoader compact title="Loading projects" /></div>;
  }

  const count = (f: Filter) => rows.filter((r) => f === "all" || (f === "yours" ? r.mine : r.st.attention)).length;
  const shown = rows.filter((r) => filter === "all" || (filter === "yours" ? r.mine : r.st.attention));
  const sel = rows.find((r) => r.key === open) ?? null;
  const newProject = <Button kind="primary" disabled={quark.starting} onClick={() => void quark.open("#/new")} data-testid="new-project">{quark.starting ? "Starting Quark…" : "New project"}</Button>;
  const openHref = (r: Row) => quarkHref(r.p.runtime, `#/p/${encodeURIComponent(r.p.id)}`);
  const monthHours = sel && data.usage?.clusters[sel.p.runtime]?.awake_hours;

  return (
    <div className="flex w-full max-w-[1040px] flex-col gap-5" data-testid="projects-page">
      <PageHead title="Projects" sub={admin ? `Every project in ${org.name} and how it is doing.` : `Your projects in ${org.name}.`} action={newProject} />
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}
      {quark.error && <Banner tone="danger" title="Quark didn't open.">{quark.error}</Banner>}
      {admin && rows.length > 0 && (
        <div className="flex flex-wrap items-center gap-2" role="group" aria-label="Show">
          <FilterChip label="All" count={count("all")} selected={filter === "all"} onClick={() => setFilter("all")} testid="filter-all" />
          <FilterChip label="Yours" count={count("yours")} selected={filter === "yours"} onClick={() => setFilter("yours")} testid="filter-yours" />
          <FilterChip label="Needs attention" count={count("attention")} selected={filter === "attention"} onClick={() => setFilter("attention")} testid="filter-attention" />
        </div>
      )}
      <Table label={admin ? `Projects in ${org.name}` : "Your projects"} testid="projects"
        head={[{ label: "Project" }, ...(admin ? [{ label: "Owner" }] : []), { label: "State" }, { label: "Repos" }, { label: "Last active" }, { label: "Open", hidden: true }]}
        empty={shown.length === 0 ? (rows.length === 0
          ? <EmptyState title="No projects yet" action={<Button disabled={quark.starting} onClick={() => void quark.open("#/new")}>{quark.starting ? "Starting Quark…" : "Start a project in Quark"}</Button>}>Projects are created in Quark. Yours will show here with their state.</EmptyState>
          : <EmptyState title="No project matches" action={<Button onClick={() => setFilter("all")}>Clear filters</Button>} />) : undefined}>
        {shown.map((r) => (
          <tr key={r.key} data-testid="project" className="hover:bg-selection-subtle">
            <Td grow>
              <button type="button" onClick={() => show(r.key)} aria-label={`${r.p.name}: details`} data-testid="project-name"
                className="block max-w-full cursor-pointer truncate rounded-s border-0 bg-transparent p-0 text-left font-sans text-control font-semibold text-fg hover:underline hover:underline-offset-3 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent">{r.p.name}</button>
            </Td>
            {admin && (
              <Td>
                {r.owner ? <span className="flex max-w-[220px] items-center gap-2"><PersonMark name={r.owner.name} login={r.owner.login} avatarUrl={r.owner.avatar_url} /><span className="truncate">{r.owner.name}</span>{r.mine && <Badge>You</Badge>}</span> : <span className="text-dim">—</span>}
              </Td>
            )}
            <Td><StatePill state={r.st.state} label={r.st.label} /></Td>
            <Td className="tabular-nums text-dim">{r.p.repos}</Td>
            <Td className="text-dim">{lastActive(r.p.last_active ?? r.p.updated_at)}</Td>
            <Td right>{r.mine && <ButtonLink href={openHref(r)} className="h-7 px-2.5 text-s" aria-label={`Open ${r.p.name}`}>Open</ButtonLink>}</Td>
          </tr>
        ))}
      </Table>
      {rows.length > 0 && (
        <p className="m-0 text-s text-dim" data-testid="projects-note">
          {rows.length} {rows.length === 1 ? "project" : "projects"}. {admin ? "You can open your own projects. Other people's projects are private to them."
            : "Projects are private to you. Admins can see that they exist and how much they have used."}
        </p>
      )}

      <Drawer open={!!sel} onOpenChange={(o) => { if (!o) show(null); }} kicker="Project" title={sel?.p.name ?? ""} testid="project-drawer"
        footer={sel?.mine ? <ButtonLink kind="primary" href={openHref(sel)}>Open in Quark</ButtonLink> : undefined}>
        {sel && (
          <>
            {sel.st.problem && <Banner tone="danger" title={`${sel.st.label}.`} action={admin ? <ButtonLink href={usageHref(sel.p.runtime)}>See usage</ButtonLink> : undefined}>{sel.st.problem}</Banner>}
            <Facts rows={[
              ["Owner", sel.owner ? <span key="o" className="flex items-center gap-2"><PersonMark name={sel.owner.name} login={sel.owner.login} avatarUrl={sel.owner.avatar_url} />{sel.owner.name}{sel.mine && <Badge>You</Badge>}</span> : "—"],
              ["State", <StatePill key="s" state={sel.st.state} label={sel.st.label} />],
              ["Repositories", sel.p.repositories?.length ? sel.p.repositories.join(", ") : String(sel.p.repos)],
              ...(sel.p.created_at ? [["Created", new Date(sel.p.created_at).toLocaleDateString(undefined, { dateStyle: "medium" })] as [string, React.ReactNode]] : []),
              ["Last active", lastActive(sel.p.last_active ?? sel.p.updated_at)],
              ...(admin && monthHours !== undefined && monthHours !== null ? [["This month", `${hours(monthHours)} awake, with ${sel.mine ? "your" : "the owner's"} other projects`] as [string, React.ReactNode]] : []),
            ]} />
            {!sel.mine && (
              <div className="flex flex-col gap-1">
                <b className="font-semibold">Why you can't open it</b>
                <span className="text-dim">Projects are private to their owner. As an admin you can see that it exists, its state and its usage.</span>
                {sel.owner?.login && <a className="text-link no-underline hover:underline hover:underline-offset-3" href={`https://github.com/${encodeURIComponent(sel.owner.login)}`} target="_blank" rel="noreferrer">{sel.owner.name.split(/\s+/)[0]} on GitHub</a>}
              </div>
            )}
          </>
        )}
      </Drawer>
    </div>
  );
}
