// What happened while you were away: how much and when, then three lanes, what needs you, what failed and
// what got done, each with the button that takes you on. All projects shows it when you come back; the
// project Overview draws its bars over the digest of the project's own log.
import { useEffect, useMemo, useState } from "react";
import { ActivityEntry, ActivityRef, api, Task } from "../api";
import { Away, markAwayRead, useAway } from "../away";
import { href } from "../nav";
import { awayRange, recapOf, RecapItem, recapSummary, sparkBars } from "../recap";
import { unlistedIds } from "../shell/groups";
import { useShowHidden } from "../shell/reveal";
import { useStore } from "../store";
import { Button, ButtonLink, EventSpark, Lane, LaneCard, ProjectLabel, SectionLabel, type PillState } from "../ui";
import { BeadText } from "../ui/BeadText";
import { ago } from "../util";

const PAGE = 500;
/** The most pages one recap reads: a busier stretch shows its latest part and says so. */
const PAGES = 4;

/** Activity between two times, newest first, for one project or all. `cut` when there was more than it read. */
export function useActivityBetween(project: string | undefined, from: string | null, to: string | null) {
  const connected = useStore((s) => s.connected);
  const [got, setGot] = useState<{ entries: ActivityEntry[]; cut: boolean } | null>(null);
  useEffect(() => {
    if (!from || !to || !connected) return;
    let live = true;
    void (async () => {
      const entries: ActivityEntry[] = [];
      let before: number | undefined, cut = false;
      for (let n = 0; n < PAGES; n++) {
        const q = { limit: PAGE, before };
        const p = await (project ? api.projectActivity(project, q) : api.allActivity(q));
        entries.push(...p.entries);
        const last = p.entries[p.entries.length - 1];
        cut = p.more && !!last && last.at >= from;
        if (!cut) break;
        before = last.seq;
      }
      if (live) setGot({ entries: entries.filter((e) => e.at >= from && e.at <= to), cut });
    // An older quarkd has no timeline: nothing to recap.
    })().catch(() => { if (live) setGot(null); });
    return () => { live = false; };
  }, [project, from, to, connected]);
  return got;
}

/** The bars alone, for a screen that already lists what happened. */
export function ActivitySpark({ project, from, to }: { project: string; from: string; to: string }) {
  const got = useActivityBetween(project, from, to);
  const [a, b] = [Date.parse(from), Date.parse(to)];
  const bars = useMemo(() => got && sparkBars(got.entries, a, b), [got, a, b]);
  if (!bars || !got?.entries.length || b <= a) return null;
  const range = awayRange(from, to).split(" to ");
  return <EventSpark bars={bars} label={`${got.entries.length} events, ${range.join(" to ")}`} from={range[0]} to={range[1]} testid="activity-spark" />;
}

const where = (i: RecapItem, tasks: Record<string, Task>): { to: string; label: string } => {
  const r = i.ref, pid = i.projectId;
  switch (r?.kind) {
    case "decision": return { to: href({ name: "decisions", project: pid, id: r.id }), label: "Answer" };
    case "memory": return { to: href({ name: "memory", project: pid, id: r.id }), label: "Review" };
    case "pull_request": return r.id.startsWith("http") ? { to: href({ name: "pulls", project: pid }), label: "Open PRs" } : { to: href({ name: "pulls", project: pid, id: r.id }), label: "Open PR" };
    case "issue": return { to: href({ name: "issues", project: pid, id: r.id || undefined }), label: r.id ? "Open issue" : "Open issues" };
    case "artifact": return { to: href({ name: "library", project: pid }), label: "Open library" };
  }
  const task = r?.kind === "task" ? r.id : i.taskId;
  return task && tasks[task] ? { to: href({ name: "task", id: task }), label: "Open worker" } : { to: href({ name: "project", id: pid }), label: "Open project" };
};

const SHOWN = 2;

function RecapLane({ state, title, word, items, primary }: { state: PillState; title: string; word: string; items: RecapItem[]; primary?: boolean }) {
  const tasks = useStore((s) => s.tasks);
  const [all, setAll] = useState(false);
  return (
    <Lane state={state} title={title} count={items.length} framed={false} testid={`recap-${state}`}>
      {(all ? items : items.slice(0, SHOWN)).map((i) => {
        const go = where(i, tasks);
        return <LaneCard key={i.key} state={state} kind={i.stuck ? "Stuck" : word} project={<ProjectLabel project={i.projectId} size="sm" />} when={ago(i.at)}
          title={<BeadText text={i.text} project={i.projectId} />} testid="recap-card"
          actions={<ButtonLink kind={primary ? "primary" : "secondary"} href={go.to}>{go.label}</ButtonLink>} />;
      })}
      {items.length > SHOWN && <Button kind="quiet" onClick={() => setAll(!all)}>{all ? "Show fewer" : `Show ${items.length - SHOWN} more`}</Button>}
    </Lane>
  );
}

/** All projects' recap, while there is a stretch you have not marked as read. */
export function WhileYouWereAway() {
  const away = useAway();
  return away ? <Recap away={away} /> : null;
}

function Recap({ away }: { away: Away }) {
  const got = useActivityBetween(undefined, away.from, away.to);
  const decisions = useStore((s) => s.decisions);
  const memories = useStore((s) => s.memoryProposals);
  const tasks = useStore((s) => s.tasks);
  const projects = useStore((s) => s.projects);
  const showHidden = useShowHidden();
  const r = useMemo(() => {
    if (!got) return null;
    const unlisted = unlistedIds(projects, showHidden);
    const open = (x: ActivityRef) => (x.kind === "decision" ? decisions[x.id]?.state === "open"
      : x.kind === "memory" ? memories[x.id]?.state === "proposed" : x.kind === "task" && tasks[x.id]?.state === "blocked");
    return recapOf(got.entries.filter((e) => projects[e.project_id] && !unlisted.has(e.project_id)), away.from, away.to, open);
  }, [got, away, decisions, memories, tasks, projects, showHidden]);
  if (!r || !r.events) return null;
  const range = awayRange(away.from, away.to);
  const [from, to] = range.split(" to ");
  return (
    <section className="home-section" aria-label="While you were away" data-testid="recap">
      <SectionLabel right={<Button kind="quiet" onClick={markAwayRead} data-testid="recap-mark-read">Mark as read</Button>}>While you were away</SectionLabel>
      <div className="flex min-w-0 flex-col gap-4 rounded-l border border-line bg-surface-1 px-4 py-3.5">
        <p className="m-0 text-control text-dim" data-testid="recap-summary">{range} · {recapSummary(r)}{got?.cut && " · only the latest part of a busy stretch"}</p>
        <EventSpark bars={r.bars} label={`${recapSummary(r)}, ${range}`} from={from} to={to} testid="recap-spark" />
        {(r.needs.length > 0 || r.failed.length > 0 || r.done.length > 0) && (
          <div className="grid grid-cols-[repeat(auto-fit,minmax(260px,1fr))] items-start gap-3.5">
            {r.needs.length > 0 && <RecapLane state="needs" title="Needs you" word="Asked" items={r.needs} primary />}
            {r.failed.length > 0 && <RecapLane state="failed" title="Failed" word="Failed" items={r.failed} />}
            {r.done.length > 0 && <RecapLane state="done" title="Done" word="Done" items={r.done} />}
          </div>
        )}
      </div>
    </section>
  );
}
