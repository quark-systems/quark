// Project dashboard, Overview tab: the project's goal and four numbers up top, then what happened
// since you last looked beside where it runs, then every worker now, folded from the daemon's event log. The last visit's place in the log is remembered per viewer;
// the digest stays anchored there for the whole visit until "Mark as read".
import React, { useEffect, useMemo, useRef, useState } from "react";
import { api, DigestItem, DigestKind, NotAvailable, ProjectOverview, PulseState, TaskPulse } from "../../api";
import { go, href } from "../../nav";
import { externalLink } from "../../links";
import { isPaused, useCapabilities, useStore } from "../../store";
import { ago, errText } from "../../util";
import { Unavailable } from "../../components/Unavailable";
import { ActivitySpark } from "../../components/Recap";
import { CommandButton } from "../../components/CoordinatorCommand";
import { HarnessLogo } from "../../components/WorkerCard/HarnessLogo";
import { ProjectHostSlice } from "../../components/hosts/ProjectHostSlice";
import { lastSeen, PULSE, saveSeen, summarize } from "./summary";
import "./settings.css";
import "./overview.css";
import { BeadText } from "../../ui/BeadText";
import { useLabels } from "../../persona";
import { ArtifactCard } from "../../ui";
import { libraryList, makerOf } from "../../artifacts";
import { openArtifact } from "../../shell/projectPanel";
import { ProjectLabel } from "../../ui/ProjectLabel";
import { officeOf, teamsOf, waitsOf, type Waits } from "../../projectGroups";
import { TeamMenu } from "../../components/TeamMenu";

/** How often the tab re-reads while open; the daemon folds new log entries on each read. */
const REFRESH_MS = 5000;
/** How often the links between projects are read again: as often as the daemon checks their blockers. */
const WAITS_MS = 30_000;

const KIND: Record<DigestKind, { label: string; color: string }> = {
  decision_opened: { label: "Decision", color: "var(--violet)" },
  decision_resolved: { label: "Resolved", color: "var(--fg-dim)" },
  done: { label: "Done", color: "var(--green)" },
  failed: { label: "Failed", color: "var(--red)" },
  spawned: { label: "Started", color: "var(--blue)" },
};

export function Overview({ project: pid }: { project: string }) {
  const project = useStore((s) => s.projects[pid]);
  const connected = useStore((s) => s.connected);
  const paused = useStore((s) => s.asleep || s.authExpired);
  const caps = useCapabilities();
  // First visit: digest the whole log.
  const [since, setSince] = useState(() => lastSeen(pid) ?? 0);
  const firstVisit = useRef(lastSeen(pid) === null);
  const saved = useRef(false);
  const [o, setO] = useState<ProjectOverview | null>(null);
  const [unavailable, setUnavailable] = useState(false);
  const [loadErr, setLoadErr] = useState<string | null>(null);

  useEffect(() => {
    if (paused) return;
    let live = true;
    const load = () => {
      if (isPaused()) return;
      api.projectOverview(pid, since).then((r) => {
        if (!live) return;
        setO(r); setLoadErr(null);
        // The next visit digests from here; this one keeps its anchor.
        if (!saved.current) { saved.current = true; saveSeen(pid, r.head); }
      }).catch((e) => {
        if (!live) return;
        if (e instanceof NotAvailable) setUnavailable(true); else setLoadErr(errText(e));
      });
    };
    void load();
    const t = setInterval(load, REFRESH_MS);
    return () => { live = false; clearInterval(t); };
  }, [pid, since, connected, paused]);

  const markRead = () => {
    if (!o) return;
    saveSeen(pid, o.head);
    firstVisit.current = false;
    setSince(o.head);
  };

  if (!project) {
    return <div className="empty">{connected ? "This project does not exist on the daemon." : "Waiting for the daemon…"}</div>;
  }
  const d = o?.digest;
  const counts = o?.live.counts;
  return (
    <>
      <div className="screen settings overview">
        {unavailable && <Unavailable what="The Project overview" endpoint={`GET /v1/projects/${pid}/overview`} />}
        {loadErr && <div className="set-error" role="alert">{loadErr}</div>}
        {o?.error && <div className="set-error" role="alert" data-testid="overview-error">The event log could not be read: {o.error}</div>}
        <div className="set-body ov-body">
          {project.goal && (
            <div className="ov-goal" data-testid="overview-goal">
              <span className="faint">Goal</span>
              <p>{project.goal}</p>
            </div>
          )}
          <Cards pid={pid} counts={counts} />
          <Office pid={pid} />
          <Teams pid={pid} />
          <PinnedArtifacts pid={pid} />
          <div className="ov-columns">
          <section className="set-section" data-testid="overview-digest">
            <div className="ov-head">
              <h2>{firstVisit.current ? "Since the log began" : "Since you last looked"}</h2>
              {d?.from && <span className="faint">{ago(d.from)}</span>}
              <span className="spacer" />
              {d && d.events > 0 && <button className="btn" onClick={markRead} data-testid="overview-mark-read">Mark as read</button>}
            </div>
            {d && <p className="ov-summary" data-testid="overview-summary">{summarize(d)}</p>}
            {d?.from && d.to && <ActivitySpark project={pid} from={d.from} to={d.to} />}
            {d && d.highlights.length > 0 && (
              <ul className="ov-list" data-testid="overview-highlights">
                {d.highlights.map((h) => <Highlight key={h.seq} h={h} pid={pid} />)}
              </ul>
            )}
            {d?.truncated && <p className="faint">Showing the newest {d.highlights.length}.</p>}
          </section>

          {caps.hosts && (
            <section className="set-section" data-testid="overview-hosts">
              <div className="ov-head"><h2>Where it runs</h2></div>
              <ProjectHostSlice project={pid} />
            </section>
          )}
          </div>

          <section className="set-section" data-testid="overview-now">
            <div className="ov-head">
              <h2>Workers now</h2>
              {o?.live.last_activity && <span className="faint" data-testid="overview-last-activity">last activity {ago(o.live.last_activity)}</span>}
              <span className="spacer" />
              <CommandButton cid={pid} command="status_report" kind="secondary" onRan={() => go({ name: "project", id: pid })} />
            </div>
            {o && o.live.tasks.length === 0 && <p className="faint">No task has reported anything yet.</p>}
            {o && o.live.tasks.length > 0 && (
              <ul className="ov-list" data-testid="overview-tasks">
                {o.live.tasks.map((t) => <Pulse key={t.engine_task} t={t} pid={pid} />)}
              </ul>
            )}
          </section>

        </div>
      </div>
    </>
  );
}

const ACTIVE: PulseState[] = ["working", "needs_decision", "blocked", "paused"];
const usd = (n: number) => `$${n < 10 ? n.toFixed(2) : Math.round(n)}`;
const sameDay = (iso: string | null | undefined) => !!iso && new Date(iso).toDateString() === new Date().toDateString();

/** The four numbers at the top: workers, issues ready, PRs merged today, spend today. */
function Cards({ pid, counts }: { pid: string; counts?: Record<PulseState, number> }) {
  const prs = useStore((s) => s.pullRequests);
  const beadsActivity = useStore((s) => s.beadsActivity[pid] ?? 0);
  const [issues, setIssues] = useState<{ ready: number; blocked: number } | null | "none">(null);
  const [spend, setSpend] = useState<number | null | "none">(null);

  useEffect(() => {
    let live = true;
    Promise.all([api.issues(pid, "ready"), api.issues(pid, "blocked")])
      .then(([r, b]) => { if (live) setIssues({ ready: r.length, blocked: b.length }); })
      .catch(() => { if (live) setIssues("none"); });
    return () => { live = false; };
  }, [pid, beadsActivity]);
  useEffect(() => {
    let live = true;
    api.projectMetrics(pid, 1).then((m) => {
      if (!live) return;
      const sp = m.spend;
      setSpend(sp && (sp.workers.usd != null || sp.coordinator.usd != null) ? (sp.workers.usd ?? 0) + (sp.coordinator.usd ?? 0) : "none");
    }).catch(() => { if (live) setSpend("none"); });
    return () => { live = false; };
  }, [pid]);

  const mine = useMemo(() => Object.values(prs).filter((p) => p.project_id === pid), [prs, pid]);
  const merged = mine.filter((p) => p.state === "merged" && sameDay(p.merged_at)).length;
  const open = mine.filter((p) => p.state === "open" || p.state === "draft").length;
  const active = counts ? ACTIVE.reduce((n, k) => n + counts[k], 0) : null;
  const breakdown = counts ? ACTIVE.filter((k) => counts[k]).map((k) => `${counts[k]} ${PULSE[k].label.toLowerCase()}`).join(", ") : "";

  return (
    <div className="ov-cards">
      <Card testid="overview-card-workers" label="Workers" value={active ?? "…"} sub={active ? breakdown : "none running"} />
      <Card testid="overview-card-issues" label="Issues ready" value={issues === null ? "…" : issues === "none" ? "—" : issues.ready}
        sub={issues === "none" ? "Beads is not set up" : issues && issues.blocked ? `${issues.blocked} blocked` : ""} />
      <Card testid="overview-card-merged" label="Merged today" value={merged} sub={`${open} open PR${open === 1 ? "" : "s"}`} />
      <Card testid="overview-card-spend" label="Spend today" value={spend === null ? "…" : spend === "none" ? "—" : usd(spend)}
        sub={spend === "none" ? "not reported" : "workers and coordinator"} />
    </div>
  );
}

function Card({ testid, label, value, sub }: { testid: string; label: string; value: React.ReactNode; sub: string }) {
  return (
    <div className="ov-card" data-testid={testid}>
      <span className="ov-card-label">{label}</span>
      <span className="ov-card-value">{value}</span>
      <span className="ov-card-sub">{sub || "\u00a0"}</span>
    </div>
  );
}

function TaskName({ taskId, title, engineTask, pid }: { taskId?: string | null; title?: string | null; engineTask?: string | null; pid: string }) {
  const name = title ? <BeadText text={title} project={pid} /> : engineTask ?? "Project";
  const cls = "ov-task" + (title ? "" : " mono");
  return taskId ? <a className={cls} href={href({ name: "task", id: taskId })}>{name}</a> : <span className={cls}>{name}</span>;
}

function Pulse({ t, pid }: { t: TaskPulse; pid: string }) {
  const p = PULSE[t.state];
  return (
    <li className="ov-row" data-testid="overview-task" data-state={t.state}>
      <span className="ov-dot" style={{ background: p.color }} title={p.label.replace(" today", "")} />
      <div className="ov-main">
        <div className="ov-line">
          <TaskName taskId={t.task_id} title={t.title} engineTask={t.engine_task} pid={pid} />
          {t.open_decisions.length > 0 && <span className="pill ov-decision" title="Open decisions">{t.open_decisions.join(", ")}</span>}
          {t.pull_request && <a className="ov-link mono" href={t.pull_request} target="_blank" rel="noreferrer">{prLabel(t.pull_request)}</a>}
        </div>
        <div className="ov-note dim" title={t.note}><span className="mono faint">{t.verb}</span> <BeadText text={t.note} project={pid} /></div>
      </div>
      {t.harness && <span className="ov-agent faint" title={t.model ? `${t.harness} · ${t.model}` : t.harness}><HarnessLogo harness={t.harness} size={14} />{t.model && <span className="mono">{t.model}</span>}</span>}
      <span className="ov-when faint">{ago(t.at)}</span>
    </li>
  );
}

function Highlight({ h, pid }: { h: DigestItem; pid: string }) {
  const k = KIND[h.kind];
  return (
    <li className="ov-row" data-testid="overview-highlight" data-kind={h.kind}>
      <span className="ov-kind" style={{ color: k.color }}>{k.label}</span>
      <div className="ov-main">
        <div className="ov-line">
          <TaskName taskId={h.task_id} title={h.title} engineTask={h.engine_task} pid={pid} />
          {h.url && <a className="ov-link mono" {...externalLink(h.url)}>{prLabel(h.url)}</a>}
        </div>
        {h.text && <div className="ov-note dim" title={h.text}><BeadText text={h.text} project={pid} /></div>}
      </div>
      <span className="ov-when faint">{ago(h.at)}</span>
    </li>
  );
}

/** `owner/repo#12` for a pull request URL. */
function prLabel(url: string): string {
  const m = /([^/]+\/[^/]+)\/pull\/(\d+)/.exec(url);
  return m ? `${m[1]}#${m[2]}` : "pull request";
}

/** The library's pinned artifacts, so what the team keeps coming back to is one click away. */
function PinnedArtifacts({ pid }: { pid: string }) {
  const all = useStore((s) => s.artifacts);
  const tasks = useStore((s) => s.tasks);
  const l = useLabels(pid);
  const pinned = useMemo(() => libraryList(all, pid).filter((a) => a.pinned), [all, pid]);
  if (!pinned.length) return null;
  return (
    <section className="set-section" data-testid="overview-pinned">
      <div className="ov-head">
        <h2>Pinned in the library</h2>
        <span className="spacer" />
        <a href={href({ name: "library", project: pid })}>Library</a>
      </div>
      <div className="artifact-grid">
        {pinned.map((a) => (
          <ArtifactCard key={a.id} kind={a.kind} title={a.title} summary={a.summary ?? undefined} maker={makerOf(a.created_by, tasks, l.Role("coordinator")).label}
            version={a.current_version} updated={ago(a.updated_at)} pinned href={href({ name: "artifact", project: pid, slug: a.slug })}
            onOpen={() => { openArtifact(pid, a.slug); go({ name: "artifact", project: pid, slug: a.slug }); }} />
        ))}
      </div>
    </section>
  );
}

/** Worker states that count as work under way on a team's row. */
const UNDER_WAY = new Set(["queued", "running", "needs_decision", "blocked", "in_review"]);

/** A program office's teams, each with its work under way and open decisions. */
function Teams({ pid }: { pid: string }) {
  const projects = useStore((s) => s.projects);
  const tasks = useStore((s) => s.tasks);
  const decisions = useStore((s) => s.decisions);
  const teams = useMemo(() => teamsOf(projects, pid), [projects, pid]);
  const rows = useMemo(() => teams.map((t) => ({
    team: t,
    working: Object.values(tasks).filter((x) => x.project_id === t.id && UNDER_WAY.has(x.state)).length,
    open: Object.values(decisions).filter((d) => d.project_id === t.id && d.state === "open").length,
  })), [teams, tasks, decisions]);
  const waits = useWaits(useMemo(() => teams.map((t) => t.id), [teams]));
  if (!rows.length) return null;
  return (
    <section className="set-section" data-testid="overview-teams">
      <div className="ov-head"><h2>Teams</h2><span className="faint">{rows.length}</span></div>
      <p className="text-s text-dim">Plan here and settle what crosses teams. Each team has its own coordinator, workers and issues.</p>
      <ul className="ov-list">
        {rows.map(({ team, working, open }) => (
          <li key={team.id} className="ov-row" data-testid="overview-team">
            <div className="ov-main">
              <div className="ov-line">
                <a className="flex min-w-0" href={href({ name: "overview", project: team.id })}><ProjectLabel project={team.id} size="sm" /></a>
              </div>
              {team.goal && <div className="ov-note dim" title={team.goal}>{team.goal}</div>}
              <WaitsLine waits={waits[team.id]} project={team.id} />
            </div>
            <span className="ov-when ov-stat faint">{working} under way</span>
            {open > 0
              ? <a className="ov-when ov-stat" href={href({ name: "decisions", project: team.id })}>{open} to decide</a>
              : <span className="ov-when ov-stat faint">nothing to decide</span>}
            <TeamMenu team={team} office={pid} />
          </li>
        ))}
      </ul>
    </section>
  );
}

/** What each of `ids` waits for in other projects, and what waits for it. Empty until read. */
function useWaits(ids: string[]): Record<string, Waits> {
  const [waits, setWaits] = useState<Record<string, Waits>>({});
  useEffect(() => {
    let live = true;
    const load = () => void Promise.all(ids.map((id) => api.projectLinks(id).then((l) => [id, waitsOf(l, id)] as const, () => null)))
      .then((all) => { if (live) setWaits((was) => ({ ...was, ...Object.fromEntries(all.filter((x) => x !== null)) })); });
    load();
    const t = setInterval(() => { if (!isPaused()) load(); }, WAITS_MS);
    return () => { live = false; clearInterval(t); };
  }, [ids]);
  return waits;
}

/** One line on how a project's issues hold on other projects': who it waits for, and who waits for it. */
function WaitsLine({ waits, project: pid }: { waits?: Waits; project: string }) {
  if (!waits || (!waits.on.length && !waits.by.length)) return null;
  const list = (xs: Waits["on"]) => xs.map((x, i) => (
    <React.Fragment key={x.project}><a href={href({ name: "issues", project: x.project })}><ProjectLabel project={x.project} size="sm" /></a> <span>({x.issues}){i < xs.length - 1 && ","}</span></React.Fragment>
  ));
  return (
    <div className="ov-waits" data-testid="overview-waits" data-project={pid}>
      {waits.on.length > 0 && <span>Waits for{" "}{list(waits.on)}</span>}
      {waits.by.length > 0 && <span>Holds up{" "}{list(waits.by)}</span>}
    </div>
  );
}

/** For a team: the program office it works under. */
function Office({ pid }: { pid: string }) {
  const projects = useStore((s) => s.projects);
  const office = officeOf(projects, pid);
  const waits = useWaits(useMemo(() => (office ? [pid] : []), [office?.id, pid]));
  if (!office) return null;
  return (
    <div className="ov-goal" data-testid="overview-office">
      <span className="faint">Program office</span>
      <p><a href={href({ name: "overview", project: office.id })}><ProjectLabel project={office.id} size="sm" /></a></p>
      <WaitsLine waits={waits[pid]} project={pid} />
    </div>
  );
}
