// One turn: the person's prompt as a bubble, the agent's work, its answer as
// unboxed prose, and a footer with how long it worked. Follows MonoCode's
// UserMessageBlock, TurnDuration and CopyTurnButton (https://github.com/hardbeat920/monocode, MIT).
import { memo, ReactNode, useState } from "react";
import type { TranscriptItem } from "../../api";
import { href } from "../../nav";
import { useStore } from "../../store";
import { Button, StatusDot } from "../../ui";
import { ago, workerNamed } from "../../util";
import { rise, useTranscript } from "./context";
import type { BackgroundJob, EngineEvent } from "./events";
import { useCopy, useElapsed, useNow } from "./hooks";
import { Icon } from "./Icon";
import { CommandCard } from "./CommandCard";
import { activity, Activity, duration, Turn, turnMarkdown } from "./turns";
import { Work } from "./Work";
import { BeadMarkdown, BeadText } from "../../ui/BeadText";
import { ObjectRef } from "../../ui/ObjectRef";
import { aboutLine, parseAbout, resolveRef, type AboutLine } from "../../objectRefs";
import { splitBriefs, type BriefLine } from "../../sideChat";
import { BriefCard } from "../../ui";

export const TurnView = memo(function TurnView({ turn }: { turn: Turn }) {
  const { freshAfter, pendingNotes } = useTranscript();
  const now = useNow(turn.live);
  const doing = activity(turn, now);
  const pendingNote = turn.prompt && pendingNotes?.get(turn.prompt.id);
  return (
    <section className="tx-turn">
      {pendingNote?.card ? pendingNote.card
        : pendingNote !== undefined && turn.prompt ? <UserMessage item={turn.prompt} pending note={pendingNote.note} tone={pendingNote.tone} onEdit={pendingNote.onEdit} actions={pendingNote.actions} />
        : turn.event && turn.prompt ? <EventRow event={turn.event} id={turn.prompt.id} />
        : turn.prompt && <UserMessage item={turn.prompt} fresh={turn.prompt.id > freshAfter} />}
      {turn.parts.length > 0 && <Author turn={turn} />}
      {turn.parts.map((p, i) =>
        p.kind === "text"
          ? <AgentText key={p.item.id} item={p.item} />
          : <Work key={p.key} part={p} activity={i === turn.parts.length - 1 ? doing : null} />,
      )}
      <TurnFooter turn={turn} doing={doing} now={now} />
    </section>
  );
});

/** Who wrote what follows, and when: the agent's name over its part of the turn. */
function Author({ turn }: { turn: Turn }) {
  const { agent } = useTranscript();
  const first = turn.parts[0];
  const ts = first.kind === "text" ? first.item.ts : (first.steps[0]?.call ?? first.steps[0]?.thinking ?? first.steps[0]?.result)?.ts;
  const at = ts ? new Date(ts) : null;
  return (
    <div className="tx-author">
      <span className="tx-author-name">{agent[0].toUpperCase() + agent.slice(1)}</span>
      {at && !Number.isNaN(at.getTime()) && <time dateTime={ts!} title={at.toLocaleString()}>{at.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}</time>}
    </div>
  );
}

const EVENT_ICON: Record<EngineEvent["kind"], string> = { wake: "event", background: "event", engine: "event", warning: "warning", command: "event" };

/** A message from the engine, not a person: one quiet line, with what the session recorded behind it. */
function EventRow({ event, id }: { event: EngineEvent; id: number }) {
  const { freshAfter, project } = useTranscript();
  const [open, setOpen] = useState(false);
  if (event.items) return <WakeCard event={event} id={id} />;
  if (event.command) return <CommandCard note={event.command} id={id} raw={event.raw} />;
  if (event.job) return <JobCard job={event.job} id={id} raw={event.raw} />;
  return (
    <div className={"tx-event tx-event-" + event.kind + rise(id, freshAfter)} data-testid="engine-event">
      <button className="tx-event-row" aria-expanded={open} onClick={() => setOpen(!open)} title="What the engine sent">
        <Icon kind={EVENT_ICON[event.kind]} />
        <span className="tx-event-title"><BeadText text={event.title} project={project} /></span>
        <Icon kind={open ? "chevron-down" : "chevron-right"} />
      </button>
      {open && <pre className="tx-detail">{event.raw.trim()}</pre>}
    </div>
  );
}

/** A background job the agent started has ended: what it ran, how it ended, and its output behind a toggle. */
function JobCard({ job, id, raw }: { job: BackgroundJob; id: number; raw: string }) {
  const { freshAfter } = useTranscript();
  const [open, setOpen] = useState(false);
  const failed = job.tone === "failed";
  const label = failed ? "Failed" : job.tone === "ready" ? "Finished" : job.status[0].toUpperCase() + job.status.slice(1);
  const lines = job.output ? job.output.split("\n").length : 0;
  const facts = [
    job.exitCode !== undefined && (failed || job.exitCode !== 0) ? `exit ${job.exitCode}` : null,
    job.ranFor ? `ran ${job.ranFor}` : null,
    job.output ? `${lines} ${lines === 1 ? "line" : "lines"} of output` : job.outputFile ? "output in a file" : "no output",
  ].filter(Boolean);
  return (
    <div className={"tx-job" + (failed ? " failed" : "") + rise(id, freshAfter)} data-testid="job-card" data-status={job.status}>
      <button className="tx-job-head" aria-expanded={open} onClick={() => setOpen(!open)}
        title={job.output ? "Show what it printed" : `What ${job.from} sent`}>
        <span className="tx-job-mark"><Icon kind="shell" /></span>
        <span className="tx-job-body">
          <span className="tx-job-kicker">Background job · from {job.from}</span>
          <span className="tx-job-title">{job.description}</span>
          <span className="tx-job-detail">{facts.join(" · ")}</span>
        </span>
        <span className="tx-job-status"><StatusDot tone={job.tone} label={label} />{label}</span>
        <Icon kind={open ? "chevron-down" : "chevron-right"} />
      </button>
      {open && <pre className="tx-detail">{(job.output ?? (job.outputFile ? `Output: ${job.outputFile}` : raw)).trim()}</pre>}
    </div>
  );
}

/** What woke the coordinator: one row per thing, each opening the worker it is about. */
function WakeCard({ event, id }: { event: EngineEvent; id: number }) {
  const { freshAfter } = useTranscript();
  const tasks = useStore((s) => s.tasks);
  const { project } = useTranscript();
  const [open, setOpen] = useState(false);
  const items = event.items ?? [];
  return (
    <div className={"tx-wake" + rise(id, freshAfter)} data-testid="engine-wake">
      <button className="tx-wake-head" aria-expanded={open} onClick={() => setOpen(!open)} title="What the engine sent">
        <Icon kind="event" />
        <span>Woke the coordinator</span>
        <Icon kind={open ? "chevron-down" : "chevron-right"} />
      </button>
      <ul className="tx-wake-items">
        {items.map((item, i) => {
          const task = item.worker ? workerNamed(tasks, item.worker) : undefined;
          return (
            <li key={i} className="tx-wake-item">
              <StatusDot tone={item.tone} label={item.label} />
              <span className="tx-wake-need">{item.label}</span>
              <span className="tx-wake-text">
                {item.worker && (task
                  ? <a className="tx-wake-worker" href={href({ name: "task", id: task.id })}><BeadText text={task.title} project={task.project_id} /></a>
                  : <span className="tx-wake-worker">{item.worker}</span>)}
                {item.text && <BeadMarkdown inline className="md" text={item.text} project={project} />}
              </span>
            </li>
          );
        })}
      </ul>
      {open && <pre className="tx-detail">{event.raw.trim()}</pre>}
    </div>
  );
}

export function UserMessage({ item, pending, note, tone, onEdit, actions, fresh }: {
  item: Pick<TranscriptItem, "text" | "ts" | "truncated">; pending?: boolean; note?: ReactNode; tone?: "error"; actions?: ReactNode;
  /** Edit it in place (a queued message); resolves `false` when saving failed. */
  onEdit?: (text: string) => Promise<boolean>;
  fresh?: boolean;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const { project } = useTranscript();
  // A side chat's brief shows as its card, not its text: alone, or after the message it came with.
  const carried = splitBriefs(item.text);
  const brief = draft === null && !carried.body && carried.briefs.length > 0;
  const said = carried.body || item.text;
  // A message sent about a decision, worker or PR shows that object as a card, not its link.
  const parsed = parseAbout(said);
  const body = parsed ? parsed.body : said;
  const save = async () => {
    if (draft === null || !onEdit) return;
    const text = draft.trim();
    if (!text || text === body.trim()) return setDraft(null);
    setSaving(true);
    const mine = parsed ? `${aboutLine(parsed.about)}\n${text}` : text;
    const ok = await onEdit(carried.body && carried.tail ? `${mine}\n\n${carried.tail}` : mine);
    setSaving(false);
    if (ok) setDraft(null);
  };
  return (
    <div className={"tx-user msg" + (draft === null && carried.briefs.length ? " tx-brief" : "") + (pending ? " pending" : "") + (tone === "error" ? " failed" : "") + (pending || fresh ? " tx-rise" : "")}>
      {draft !== null ? (
        <div className="tx-edit" data-testid="queued-edit">
          <textarea aria-label="Edit queued message" value={draft} autoFocus rows={Math.min(8, draft.split("\n").length + 1)}
            onChange={(e) => setDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") { e.preventDefault(); setDraft(null); }
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) { e.preventDefault(); void save(); }
            }} />
          <div className="tx-edit-actions">
            <Button kind="quiet" onClick={() => setDraft(null)}>Cancel</Button>
            <Button kind="primary" disabled={saving || !draft.trim()} onClick={() => void save()}>{saving ? "Saving…" : "Save"}</Button>
          </div>
        </div>
      ) : brief ? null : parsed ? (
        <div className="tx-bubble tx-about" data-testid="about-message">
          <AboutCard about={parsed.about} />
          {body.trim() && <div className="tx-about-body">{body}</div>}
        </div>
      ) : <div className="tx-bubble">{body}</div>}
      {draft === null && carried.briefs.map((b, i) => <SentBriefCard key={i} brief={b} pending={pending} />)}
      {draft === null && (
        <div className="tx-meta">
          {note ?? ago(item.ts)}{item.truncated && " · truncated"}
          {onEdit && <> · <button type="button" className="tx-link" data-testid="queued-edit-open" onClick={() => setDraft(body)}>Edit</button></>}
          {actions}
        </div>
      )}
    </div>
  );
}

/** A side chat's brief as the coordinator got it. */
function SentBriefCard({ brief, pending }: { brief: BriefLine; pending?: boolean }) {
  const { project } = useTranscript();
  return (
    <BriefCard intent={brief.intent} ask={brief.ask} because={brief.because} open={brief.stillOpen.join("; ") || undefined}
      from={project ? <a href={href({ name: "sidechat", project, chat: brief.chatId })}>{brief.update ? "Update from" : "From"} side chat: {brief.title}</a> : `Side chat: ${brief.title}`}
      state={pending ? { state: "queued", label: "Queued" } : { state: "done", label: "Delivered" }} testid="transcript-brief" className="w-full min-w-0" />
  );
}

/** The decision, worker, PR or artifact a message is about, live from the store. */
function AboutCard({ about }: { about: AboutLine }) {
  const tasks = useStore((s) => s.tasks);
  const pullRequests = useStore((s) => s.pullRequests);
  const decisions = useStore((s) => s.decisions);
  const artifacts = useStore((s) => s.artifacts);
  const r = resolveRef(about, { tasks, pullRequests, decisions, artifacts });
  return <ObjectRef kind={r.kind} tag={r.tag} status={r.status} href={r.href} title={<BeadText text={r.title} project={r.project} />} />;
}

const AgentText = memo(function AgentText({ item }: { item: TranscriptItem }) {
  const { freshAfter, project } = useTranscript();
  return (
    <div className={"tx-text" + rise(item.id, freshAfter)}>
      <BeadMarkdown className="md" text={item.text} project={project} />
      {item.truncated && <div className="tx-meta">Truncated by the daemon.</div>}
    </div>
  );
});

function TurnFooter({ turn, doing, now }: { turn: Turn; doing: Activity | null; now: number }) {
  const { agent } = useTranscript();
  const elapsed = useElapsed(doing === "working" ? turn.startedAt : undefined);
  const { copied, copy } = useCopy();
  const who = agent[0].toUpperCase() + agent.slice(1);
  if (doing === "listening") {
    // Waiting on the watcher costs nothing: no timer, no shimmer.
    return (
      <div className="tx-footer listening" data-testid="agent-activity">
        <span className="tx-listen" aria-hidden="true" />{who} is listening for project events
      </div>
    );
  }
  if (doing === "quiet") {
    return (
      <div className="tx-footer quiet" data-testid="agent-activity" title="Nothing has been recorded since then">
        {who} is idle · nothing new for {duration(now - turn.endedAt!)}
      </div>
    );
  }
  if (doing === "working") {
    return (
      <div className="tx-footer live" data-testid="agent-activity">
        <span className="shimmer">{who} is {turn.event ? "handling a project event" : "working"}</span>
        {elapsed !== undefined && <span className="faint"> · {duration(elapsed)}</span>}
      </div>
    );
  }
  const worked = turn.startedAt !== undefined && turn.endedAt !== undefined ? turn.endedAt - turn.startedAt : 0;
  // Engine events are routine: how long one took to handle is not worth a line.
  const showWorked = !!turn.prompt && !turn.event && worked >= 1000;
  const answered = turn.parts.some((p) => p.kind === "text");
  if (!showWorked && !answered) return null;
  return (
    <div className="tx-footer">
      {showWorked && <><Icon kind="check" /> Worked for {duration(worked)}</>}
      {answered && (
        <button className="tx-copy" onClick={() => copy(turnMarkdown(turn))} aria-label="Copy this turn" title="Copy this turn as Markdown">
          <Icon kind={copied ? "check" : "copy"} />{copied && <span>Copied</span>}
        </button>
      )}
    </div>
  );
}
