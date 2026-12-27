// All projects, the app's home: what needs you across every project (oldest first), open PRs,
// and one card per project. The decisions inbox and PR center open from here. Archived projects
// are left out, except under the Archived filter, where each can be brought back.
import React, { useMemo, useState } from "react";
import type { Project } from "../api";
import { href } from "../nav";
import { useCapabilities, useStore } from "../store";
import { ago, isActive } from "../util";
import { CountBadge, ProjectLabel, SectionLabel, StatusDot } from "../ui";
import { useAttention } from "../shell/NextAttention";
import { AttentionKind } from "../shell/attention";
import { archivedIds, unlistedIds } from "../shell/groups";
import { useShowHidden } from "../shell/reveal";
import { UnarchiveButton } from "../components/ProjectLifecycle";
import { BeadText } from "../ui/BeadText";
import { WhileYouWereAway } from "../components/Recap";
import { ClusterWelcome } from "../components/ClusterWelcome";
import { WaitingForQuark } from "../ui/QuarkLoader";
import { onCluster } from "../cloud";

const KIND: Record<AttentionKind, { label: string; tone: "needs-you" | "failed" }> = {
  decision: { label: "Decision", tone: "needs-you" },
  pr: { label: "Check failed", tone: "failed" },
  worker: { label: "Worker stuck", tone: "failed" },
};
type Filter = "all" | AttentionKind;

interface Row { p: Project; active: number; waiting: number }

export function Projects() {
  const projects = useStore((s) => s.projects);
  const tasks = useStore((s) => s.tasks);
  const prs = useStore((s) => s.pullRequests);
  const connected = useStore((s) => s.connected);
  const caps = useCapabilities();
  const queue = useAttention();
  const [filter, setFilter] = useState<Filter>("all");
  const [showArchived, setShowArchived] = useState(false);
  const archived = useMemo(() => archivedIds(projects), [projects]);
  const showHidden = useShowHidden();
  const unlisted = useMemo(() => unlistedIds(projects, showHidden), [projects, showHidden]);

  const counts = useMemo(() => {
    const c: Record<Filter, number> = { all: queue.length, decision: 0, pr: 0, worker: 0 };
    for (const i of queue) c[i.kind]++;
    return c;
  }, [queue]);
  const shown = filter === "all" ? queue : queue.filter((i) => i.kind === filter);
  const openPrs = useMemo(() => Object.values(prs).filter((p) => (p.state === "open" || p.state === "draft") && !unlisted.has(p.project_id))
    .sort((a, b) => (b.updated_at ?? "").localeCompare(a.updated_at ?? "")), [prs, unlisted]);
  const archivedShown = showArchived && archived.size > 0;
  const rows = useMemo(() => Object.values(projects).filter((p) => !!p.archived_at === archivedShown && (!p.hidden || showHidden)).map((p) => {
    const ts = Object.values(tasks).filter((t) => t.project_id === p.id);
    return { p, active: ts.filter((t) => isActive(t.state)).length, waiting: queue.filter((i) => i.projectId === p.id).length };
  }).sort((a, b) => b.p.updated_at.localeCompare(a.p.updated_at)), [projects, tasks, queue, archivedShown, showHidden]);

  // A program office and its teams stand together, ahead of the projects on their own.
  const { offices, alone } = useMemo(() => {
    const listed = new Set(rows.map((r) => r.p.id));
    const under = (r: Row) => !!r.p.parent_id && listed.has(r.p.parent_id);
    const offices = rows.map((office) => ({ office, teams: rows.filter((r) => r.p.parent_id === office.p.id).sort((a, b) => a.p.name.localeCompare(b.p.name)) })).filter((g) => g.teams.length);
    const ids = new Set(offices.map((g) => g.office.p.id));
    return { offices, alone: rows.filter((r) => !ids.has(r.p.id) && !under(r)) };
  }, [rows]);

  return (
    <>
      <div className="header">
        <h1>All projects</h1>
        <span className="spacer" />
        {caps.import && <a className="btn" href={href({ name: "import" })} data-testid="import-projects-link">Import</a>}
        <a className="btn" href={href({ name: "new" })}>New project</a>
      </div>
      <div className="screen scroll">
        <div className="home">
          <ClusterWelcome projects={Object.values(projects).filter((p) => !p.archived_at)} />
          {rows.length === 0 && !archived.size ? (
            <div className="empty">
              {connected ? <>No projects yet. <a href={href({ name: "new" })}>Create one</a>{caps.import && <> or <a href={href({ name: "import" })}>import them</a></>} to get started.</> : <WaitingForQuark cluster={onCluster()} />}
            </div>
          ) : (
            <>
              <WhileYouWereAway />
              <section className="home-section" aria-label="Needs you">
                <SectionLabel right={
                  <div className="home-filters" role="group" aria-label="Show">
                    {(["all", "decision", "pr", "worker"] as Filter[]).map((f) => (
                      <button key={f} type="button" className={"home-chip" + (filter === f ? " on" : "")} aria-pressed={filter === f} onClick={() => setFilter(f)}
                        data-testid={`home-filter-${f}`}>
                        {f === "all" ? "Everything" : f === "decision" ? "Decisions" : f === "pr" ? "PRs" : "Workers"} {counts[f]}
                      </button>
                    ))}
                  </div>
                }>Needs you · oldest first</SectionLabel>
                {shown.length ? (
                  <div className="home-list">
                    {shown.map((i) => (
                      <a key={i.key} className="home-row" href={href(i.route)} data-testid="home-needs">
                        <StatusDot tone={KIND[i.kind].tone} />
                        <span className={"home-kind " + KIND[i.kind].tone}>{KIND[i.kind].label}</span>
                        <span className="home-title"><BeadText text={i.title} project={i.projectId} /></span>
                        <span className="home-meta"><ProjectLabel project={i.projectId} size="sm" /><span className="shrink-0">· {ago(i.since)}</span></span>
                      </a>
                    ))}
                  </div>
                ) : <p className="faint">Nothing needs you.</p>}
                <a className="home-more" href={href({ name: "decisionlog" })} data-testid="nav-inbox">All decisions{counts.decision > 0 && <span className="ui-count needs-you" data-testid="inbox-count">{counts.decision}</span>}</a>
              </section>

              <section className="home-section" aria-label="Open PRs">
                <SectionLabel>Open PRs</SectionLabel>
                {openPrs.length ? (
                  <div className="home-list">
                    {openPrs.map((p) => (
                      <a key={p.id} className="home-row" href={href({ name: "pr", id: p.id })} data-testid="home-pr">
                        <span className="home-num mono">#{p.number}</span>
                        <span className="home-title">{p.title ?? `${p.repo}#${p.number}`}</span>
                        <span className={"home-checks " + p.checks_state}>{p.state === "draft" ? "draft" : p.checks_state === "failing" ? "checks failing" : p.checks_state === "passing" ? "green" : p.checks_state === "pending" ? "checks running" : p.checks_state === "cancelled" ? "check cancelled" : "no checks"}</span>
                        <span className="home-meta"><ProjectLabel project={p.project_id} size="sm" /></span>
                      </a>
                    ))}
                  </div>
                ) : <p className="faint">No open PRs.</p>}
                <a className="home-more" href={href({ name: "prs" })} data-testid="nav-prs">All pull requests</a>
              </section>

              {archived.size > 0 && (
                <SectionLabel right={
                  <div className="home-filters" role="group" aria-label="Show projects">
                    <button type="button" className={"home-chip" + (!archivedShown ? " on" : "")} aria-pressed={!archivedShown}
                      onClick={() => setShowArchived(false)} data-testid="home-projects-active">Active</button>
                    <button type="button" className={"home-chip" + (archivedShown ? " on" : "")} aria-pressed={archivedShown}
                      onClick={() => setShowArchived(true)} data-testid="home-projects-archived">Archived {archived.size}</button>
                  </div>
                }>Projects</SectionLabel>
              )}
              {rows.length === 0 && <p className="faint">{archivedShown ? "No archived projects." : <>Every project is archived. <a href={href({ name: "new" })}>Create one</a>.</>}</p>}
              <section className="home-cards" aria-label="Projects">
                {offices.map(({ office, teams }) => (
                  <section key={office.p.id} className="home-office" aria-label={`${office.p.name} and its teams`} data-testid="home-office">
                    <ProjectCard {...office} role={`Program office · ${teams.length} team${teams.length === 1 ? "" : "s"}`} />
                    <div className="home-office-teams">{teams.map((t) => <ProjectCard key={t.p.id} {...t} />)}</div>
                  </section>
                ))}
                {alone.map((r) => <ProjectCard key={r.p.id} {...r} role={r.p.parent_id && projects[r.p.parent_id] ? `Team of ${projects[r.p.parent_id].name}` : undefined} />)}
              </section>
            </>
          )}
        </div>
      </div>
    </>
  );
}

/** One project's card. `role` says where it stands in a program office's group. */
function ProjectCard({ p, active, waiting, role }: Row & { role?: string }) {
  return (
    <a className={"project-card" + (p.archived_at ? " archived" : "")} href={href({ name: "project", id: p.id })} data-testid="project-card">
      <div className="pc-name"><ProjectLabel project={p.id} /><span className="spacer" /><CountBadge n={waiting} tone="needs-you" /></div>
      {role && <div className="pc-role">{role}</div>}
      {p.goal && <div className="pc-goal">{p.goal}</div>}
      <div className="meta">
        <span>{active} {active === 1 ? "worker" : "workers"}</span>
        {p.status && p.status !== "ready" && <span className={"pill " + (p.status === "failed" ? "red" : "yellow")}>{p.status}</span>}
        <span className="spacer" />
        {p.archived_at ? <><span title={p.archived_at}>Archived {ago(p.archived_at)}</span><UnarchiveButton project={p} /></>
          : <span>{ago(p.updated_at)}</span>}
      </div>
    </a>
  );
}
