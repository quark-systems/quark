// The project's header: its name, the tabs (Agents, Overview, Work, Issues, Pull requests, Decisions,
// Memory, Library, Metrics) and Settings. Every project screen sits under it.
import React, { useEffect, useMemo, useRef } from "react";
import { go, href, Route } from "../nav";
import { useStore } from "../store";
import { useLabels } from "../persona";
import { CountBadge, Icon, Menu, ProjectLabel, ProjectMark, type MenuAction } from "../ui";
import { groupOf } from "../projectGroups";
import { useNarrowLayout } from "./breakpoint";
import { UnarchiveButton } from "../components/ProjectLifecycle";
import { useShowHidden } from "./reveal";
import { OpenInEditor } from "./OpenInEditor";

export { buildEditorUrl } from "./OpenInEditor";

export type ProjectTab = "conversation" | "overview" | "work" | "issues" | "pulls" | "decisions" | "memory" | "library" | "metrics" | "settings";

/** The tab a project route belongs to; the older Dispatch and Automation links open Settings. */
export function tabOf(route: Route): ProjectTab | null {
  switch (route.name) {
    case "project": case "task": case "artifact": case "sidechat": return "conversation";
    case "overview": case "work": case "issues": case "pulls": case "decisions": case "memory": case "library": case "metrics": return route.name;
    case "settings": case "dispatch": case "automation": case "split": case "transfer": return "settings";
    default: return null;
  }
}

const tabRoute = (tab: Exclude<ProjectTab, "settings">, project: string): Route =>
  tab === "conversation" ? { name: "project", id: project } : { name: tab, project };

export function ProjectHeader({ project: pid, current }: { project: string; current: ProjectTab }) {
  const project = useStore((s) => s.projects[pid]);
  const decisions = useStore((s) => s.decisions);
  const proposals = useStore((s) => s.memoryProposals);
  const l = useLabels(pid);
  const open = useMemo(() => Object.values(decisions).filter((d) => d.project_id === pid && d.state === "open").length, [decisions, pid]);
  const toReview = useMemo(() => Object.values(proposals).filter((m) => m.project_id === pid && m.state === "proposed").length, [proposals, pid]);
  const tabs: { tab: Exclude<ProjectTab, "settings">; label: string; count?: React.ReactNode; testid?: string }[] = [
    { tab: "conversation", label: "Agents" },
    { tab: "overview", label: "Overview" },
    { tab: "work", label: "Work" },
    { tab: "issues", label: "Issues" },
    { tab: "pulls", label: "Pull requests" },
    { tab: "decisions", label: "Decisions", count: <span data-testid="decisions-count"><CountBadge n={open} tone="needs-you" label={`${open} open`} /></span> },
    { tab: "memory", label: l.ui("memory", "Memory"), count: toReview > 0 ? <span className="ui-count accent" data-testid="memory-count">{toReview}</span> : null },
    { tab: "library", label: "Library" },
    { tab: "metrics", label: "Metrics" },
  ];
  const tabsRef = useRef<HTMLElement>(null);
  const narrow = useNarrowLayout();
  // On a narrow window the tabs are one sideways-scrolling row: the current tab stays visible.
  // `!!project` (not the object) so the row is scrolled into view once the Project
  // loads on a direct address, without re-scrolling on every Project event.
  useEffect(() => {
    if (!narrow) return;
    // After layout: the padding effect below widens the strip in the same
    // commit, and centring against its old width would leave the tab out.
    requestAnimationFrame(() => {
      const el = tabsRef.current?.querySelector<HTMLElement>("[aria-current='page']");
      el?.scrollIntoView({ block: "nearest", inline: "center", behavior: "auto" });
    });
  }, [current, pid, !!project, narrow]);
  // The strip bleeds to the header's real edges (the opener and terminal toggle
  // reserve 52px each only where they show), and fades only while more tabs
  // follow off the right edge: recompute on scroll and on size changes.
  useEffect(() => {
    const nav = tabsRef.current;
    if (!nav) return;
    if (!narrow) {
      nav.style.marginLeft = ""; nav.style.marginRight = ""; nav.style.width = "";
      nav.dataset.overflow = "";
      return;
    }
    const update = () => {
      const header = nav.parentElement;
      if (!header) return;
      const cs = getComputedStyle(header);
      const pl = parseFloat(cs.paddingLeft), pr = parseFloat(cs.paddingRight);
      nav.style.marginLeft = `-${pl}px`;
      nav.style.marginRight = `-${pr}px`;
      nav.style.width = `calc(100% + ${pl + pr}px)`;
      nav.dataset.overflow = nav.scrollWidth - nav.clientWidth - nav.scrollLeft > 1 ? "1" : "";
    };
    update();
    nav.addEventListener("scroll", update, { passive: true });
    const ro = new ResizeObserver(update);
    ro.observe(nav);
    if (nav.parentElement) ro.observe(nav.parentElement);
    return () => { nav.removeEventListener("scroll", update); ro.disconnect(); };
    // Project loads after the first render, when the tabs first mount.
  }, [current, pid, project, narrow]);
  if (!project) return null;
  // One Settings link, drawn once: beside the name as an icon below the
  // breakpoint, after the tabs as on wide windows.
  const settings = (
    <a href={href({ name: "settings", project: pid })} className={"ph-settings" + (current === "settings" ? " on" : "")}
      aria-label="Settings" aria-current={current === "settings" ? "page" : undefined} data-testid="nav-settings">
      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true"><path d="M4 6h10M18 6h2M4 12h4M12 12h8M4 18h12" /><circle cx="16" cy="6" r="2" /><circle cx="10" cy="12" r="2" /><circle cx="18" cy="18" r="2" /></svg>
      <span className="ph-settings-text">Settings</span>
    </a>
  );
  return (
    <header className="project-header" data-testid="project-header">
      <div className="ph-name">
        <GroupSwitcher project={pid} current={current} />
        {project.status && project.status !== "ready" && (
          <span className={"pill " + (project.status === "failed" ? "red" : "yellow")} data-testid="project-status">{project.status}</span>
        )}
        {project.archived_at && <>
          <span className="pill" data-testid="project-archived" title="Its coordinator and workers are stopped">Archived</span>
          <UnarchiveButton project={project} />
        </>}
        {narrow && settings}
      </div>
      <nav className="ph-tabs" aria-label="Project" ref={tabsRef}>
        {tabs.map((t) => (
          <a key={t.tab} href={href(tabRoute(t.tab, pid))} className={"ph-tab" + (t.tab === current ? " on" : "")}
            aria-current={t.tab === current ? "page" : undefined} data-testid={`nav-${t.tab}`}>{t.label}{t.count}</a>
        ))}
      </nav>
      <OpenInEditor project={project} />
      {!narrow && settings}
    </header>
  );
}

/** The project's name. In a program office or a team it says which, and opens a menu of the office
 *  and its teams that keeps the tab you are on. */
function GroupSwitcher({ project: pid, current }: { project: string; current: ProjectTab }) {
  const projects = useStore((s) => s.projects);
  const decisions = useStore((s) => s.decisions);
  const showHidden = useShowHidden();
  const group = useMemo(() => groupOf(projects, pid), [projects, pid]);
  const title = <ProjectLabel project={pid} size="lg" nameClassName="ph-title" testid="project-title" />;
  if (!group) return title;
  const { office } = group;
  // A hidden project stays out of the menu as it does out of the lists, unless it is the one open.
  const shown = (p: { id: string; hidden?: boolean | null }) => !p.hidden || showHidden || p.id === pid;
  const teams = group.teams.filter(shown);
  const isOffice = office.id === pid;
  const to = (id: string): MenuAction => {
    const open = Object.values(decisions).filter((d) => d.project_id === id && d.state === "open").length;
    return {
      label: projects[id].name, icon: <ProjectMark project={id} />, current: id === pid, testid: `group-switch-${id}`,
      detail: open ? `${open} to decide` : undefined,
      onSelect: () => go(current === "settings" ? { name: "settings", project: id } : tabRoute(current, id)),
    };
  };
  return (
    <Menu label={`${office.name} and its teams`} width={300} groups={[
      ...(shown(office) ? [{ label: "Program office", actions: [to(office.id)] }] : []),
      ...(teams.length ? [{ label: "Teams", actions: teams.map((t) => to(t.id)) }] : []),
    ]} trigger={
      <button type="button" className="ph-group" data-testid="group-switch">
        <span className="ph-group-role" data-testid="group-role">
          {isOffice ? `Program office · ${group.teams.length} team${group.teams.length === 1 ? "" : "s"}` : `Team of ${office.name}`}
        </span>
        <span className="ph-group-name">{title}<Icon name="chevron-down" size={14} /></span>
      </button>
    } />
  );
}

/** A project screen under its header. */
export function ProjectFrame({ route, project, children }: { route: Route; project: string; children: React.ReactNode }) {
  return (
    <>
      <ProjectHeader project={project} current={tabOf(route)!} />
      {children}
    </>
  );
}
