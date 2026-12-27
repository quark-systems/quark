// The inbox: everything waiting on you, everything running, and what just failed or finished, as lanes
// of cards you can settle in place. With a project it holds only that project's; without one, every
// project's, each card naming its own. The Inbox screen and the project panel's Needs you tab show it.
import React, { useEffect, useMemo, useState } from "react";
import { InboxFilter, InboxItem, inboxItems, matches } from "../../agentInbox";
import { api, NotAvailable } from "../../api";
import { decideMemory } from "../../memoryActions";
import { href } from "../../nav";
import { screenPrompt } from "../../screenPrompt";
import { unlistedIds } from "../../shell/groups";
import { useShowHidden } from "../../shell/reveal";
import { upsertDecision, useStore } from "../../store";
import { Button, ButtonLink, Lane, LaneCard, ProjectLabel, type PillState } from "../../ui";
import { BeadMarkdown, BeadText } from "../../ui/BeadText";
import { ago, errText, savedUser } from "../../util";
import { harnessMark } from "../WorkerCard";
import { WorkerSteps } from "./WorkerSteps";

/** Everything in the inbox, for one project or all the listed ones. */
export function useInbox(project?: string): InboxItem[] {
  const decisions = useStore((s) => s.decisions);
  const memories = useStore((s) => s.memoryProposals);
  const prs = useStore((s) => s.pullRequests);
  const tasks = useStore((s) => s.tasks);
  const projects = useStore((s) => s.projects);
  const showHidden = useShowHidden();
  // Finished work ages out of the last lane, so the time moves too.
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => { const t = setInterval(() => setNow(Date.now()), 60_000); return () => clearInterval(t); }, []);
  return useMemo(() => {
    const all = inboxItems({ decisions, memories, prs, tasks }, Math.max(now, Date.now()), project ? undefined : unlistedIds(projects, showHidden));
    return project ? all.filter((i) => i.projectId === project) : all;
  }, [decisions, memories, prs, tasks, projects, showHidden, project, now]);
}

const STATE: Record<InboxItem["lane"], PillState> = { needs: "needs", running: "busy", failed: "failed", done: "done" };
/** More options than this, or long ones, are read on the full card. */
const IN_PLACE = 3;

/** One card, with the buttons that settle it. `named` shows its project. */
export function InboxCard({ item: i, named }: { item: InboxItem; named?: boolean }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const run = async (act: () => Promise<string | null | void>) => {
    if (busy) return;
    setBusy(true); setError(null);
    try { const problem = await act(); if (problem) setError(problem); }
    catch (e) { setError(e instanceof NotAvailable ? "This version of Quark can't do that here." : errText(e)); }
    finally { setBusy(false); }
  };
  const answer = (text: string) => run(async () => {
    const d = i.decision!;
    upsertDecision(await api.answerDecision(d.id, { answer: text, answered_by: savedUser().trim() || null, via: "app" }));
  });
  const btn = (label: string, act: () => unknown, kind?: "primary" | "quiet") =>
    <Button key={label} kind={kind} wrap disabled={busy} onClick={() => void act()}>{label}</Button>;

  let actions: React.ReactNode = null;
  if (i.decision) {
    const d = i.decision;
    const prompt = screenPrompt(d.question);
    // A worker's prompt is answered with the number of its choice; anything else with the option's own words.
    const options = prompt ? prompt.options.map((label, n) => ({ label, send: String(n + 1), first: n === 0 }))
      : (d.brief?.options ?? []).map((o) => ({ label: o.label, send: o.label, first: o.label === d.brief?.recommended }))
        .sort((a, b) => Number(b.first) - Number(a.first));
    const here = options.length > 0 && options.length <= IN_PLACE;
    actions = <>
      {here && options.map((o) => (
        <Button key={o.label} kind={o.first ? "primary" : "secondary"} wrap disabled={busy} onClick={() => void answer(o.send)}>
          <BeadText text={o.label} project={i.projectId} />
        </Button>
      ))}
      <ButtonLink kind={here ? "quiet" : "primary"} href={href(i.route)}>{here ? "Open" : "Review"}</ButtonLink>
    </>;
  } else if (i.memory) {
    const m = i.memory;
    actions = <>
      {btn(m.change === "forget" ? "Forget it" : "Keep it", () => run(() => decideMemory(m, true)), "primary")}
      {btn("Discard", () => run(() => decideMemory(m, false)))}
    </>;
  } else if (i.kind === "worker" && i.lane === "failed") {
    actions = <>{btn("Try again", () => run(() => api.relaunch(i.taskId!)))}{btn("Clear", () => run(() => api.clearTask(i.taskId!)), "quiet")}</>;
  }
  const steps = i.taskId && (i.lane !== "done")
    ? <Button kind="quiet" className="first:-ml-3" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? "Hide steps" : "Last steps"}</Button> : null;
  const harness = i.task?.harness ? harnessMark(i.task.harness).name : null;
  const detail = [harness, i.detail].filter(Boolean).join(" · ");
  return (
    <LaneCard state={STATE[i.lane]} kind={i.word} project={named && <ProjectLabel project={i.projectId} size="sm" />} when={ago(i.at)}
      title={<BeadMarkdown inline link={false} text={i.title} project={i.projectId} />} detail={detail ? <BeadText text={detail} project={i.projectId} /> : undefined}
      href={href(i.route)} error={error} actions={actions || steps ? <>{actions}{steps}</> : undefined} testid="inbox-card">
      {open && i.taskId && <WorkerSteps project={i.projectId} taskId={i.taskId} />}
    </LaneCard>
  );
}

/** Finished work is a record, not a to-do: the newest few, then a button for the rest. */
const DONE_SHOWN = 6;

export function InboxLanes({ items, filter = "all", layout = "board", named, only }: {
  items: InboxItem[]; filter?: InboxFilter; layout?: "board" | "list"; named?: boolean;
  /** Leave out the lanes that ask nothing of you (the project panel's Needs you tab). */
  only?: "needs-you";
}) {
  const [allDone, setAllDone] = useState(false);
  const shown = items.filter((i) => matches(i, filter));
  const lane = (l: InboxItem["lane"]) => shown.filter((i) => i.lane === l);
  const needs = lane("needs"), running = lane("running"), failed = lane("failed"), done = lane("done");
  const cards = (list: InboxItem[]) => list.map((i) => <InboxCard key={i.key} item={i} named={named} />);
  const ended = [failed.length && `${failed.length} failed`, done.length && `${done.length} done`].filter(Boolean).join(" · ") || 0;
  const everything = filter === "all" && !only;
  const rest = done.length - DONE_SHOWN;
  return (
    <div data-testid="inbox-lanes" data-layout={layout}
      className={layout === "board" ? "grid grid-cols-[repeat(auto-fit,minmax(280px,1fr))] items-start gap-3.5" : "flex flex-col gap-4"}>
      {filter !== "failed" && (
        <Lane state="needs" title="Needs you" count={needs.length} framed={layout === "board"} testid="inbox-needs"
          empty={only ? "Nothing needs you here." : "Nothing needs you."}>{cards(needs)}</Lane>
      )}
      {everything && <Lane state="busy" title="Running" count={running.length} framed={layout === "board"} testid="inbox-running" empty="No worker is running.">{cards(running)}</Lane>}
      {(everything || filter === "failed" || (only && failed.length > 0)) && (
        <Lane state={failed.length || !everything ? "failed" : "done"} title={everything ? "Failed and done" : "Failed"} count={everything ? ended : failed.length} framed={layout === "board"}
          testid="inbox-ended" empty={everything ? "Nothing failed or finished in the last day." : "Nothing failed."}>
          {cards(failed)}
          {everything && cards(allDone ? done : done.slice(0, DONE_SHOWN))}
          {everything && rest > 0 && <Button kind="quiet" onClick={() => setAllDone(!allDone)}>{allDone ? "Show fewer" : `Show ${rest} more done`}</Button>}
        </Lane>
      )}
    </div>
  );
}
