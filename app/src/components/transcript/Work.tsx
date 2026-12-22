// An agent's work in a turn: steps folded into one summary line, with edit
// previews and coordinator actions kept in view. While the agent works, the
// latest step stays visible with a running state. Layout follows MonoCode's
// WorkFoldLine and ActivityToolRow (https://github.com/hardbeat920/monocode, MIT).
import { useMemo, useState } from "react";
import type { Decision } from "../../api";
import { href } from "../../nav";
import { useStore } from "../../store";
import { ButtonLink, DecisionCard, Fit } from "../../ui";
import { actionTitle, ArtifactAction, AskAction, coordinatorAction, CoordinatorAction, SplitAction, type TransferAction } from "./actions";
import { artifactRef } from "../../objectRefs";
import { artifactBySlug } from "../../artifacts";
import { amounts, listed, plural } from "../../splitPlan";
import { ObjectRef } from "../../ui/ObjectRef";
import { rise, useTranscript } from "./context";
import { DiffCard } from "./DiffCard";
import { Icon } from "./Icon";
import { Activity, Step, stepKind, stepTitle, summarize, TurnPart } from "./turns";
import { BeadText } from "../../ui/BeadText";
import { useBeadNames } from "../../beadNames";
import { shortIdsIn } from "../../beadRefs";

type WorkPart = Extract<TurnPart, { kind: "work" }>;

/** `activity` is set on the turn's last part while the agent is still on it. */
export function Work({ part, activity }: { part: WorkPart; activity: Activity | null }) {
  const [open, setOpen] = useState(false);
  // A worker's steps sit on a rail of dots, sub-agents on a lane of their own (the coordinator
  // chat keeps its action cards instead).
  const { actions } = useTranscript();
  const work = "tx-work" + (actions ? "" : " tx-rail");
  const failed = part.steps.filter((s) => s.status === "error").length;
  if (activity) {
    // While the agent works, earlier steps fold behind one line and the latest stays in view.
    const earlier = part.steps.slice(0, -1);
    const latest = part.steps[part.steps.length - 1];
    return (
      <div className={work}>
        {earlier.length > 0 && (
          open ? earlier.map((s) => <StepRow key={s.key} step={s} />) : (
            <>
              <button className="tx-fold" onClick={() => setOpen(true)}>+{earlier.length} earlier {earlier.length === 1 ? "step" : "steps"}</button>
              <Previews steps={earlier} />
            </>
          )
        )}
        {latest && <StepRow step={latest} live={activity} />}
      </div>
    );
  }
  return (
    <div className={work}>
      <button className={"tx-fold done" + (failed ? " failed" : "")} aria-expanded={open} onClick={() => setOpen(!open)}>
        <Icon kind={failed ? "warning" : "check"} />
        {summarize(part.steps)}
        {failed > 0 && <span className="bad"> · {failed} failed</span>}
        <Icon kind={open ? "chevron-down" : "chevron-right"} />
      </button>
      {open ? part.steps.map((s) => <StepRow key={s.key} step={s} />) : <Previews steps={part.steps} />}
    </div>
  );
}

/** What stays visible when steps fold: edit previews and coordinator actions. */
function Previews({ steps }: { steps: Step[] }) {
  const { actions } = useTranscript();
  return (
    <>
      {steps.map((s) => {
        const action = actions ? coordinatorAction(s) : null;
        if (action) return <ActionCard key={s.key} id={s.key} action={action} />;
        return s.call?.tool?.diff?.length ? <DiffCard key={s.key} tool={s.call.tool} /> : null;
      })}
    </>
  );
}

function StepRow({ step, live }: { step: Step; live?: Activity }) {
  const [open, setOpen] = useState(false);
  const { actions, freshAfter } = useTranscript();
  const kind = stepKind(step);
  const tool = step.call?.tool;
  const action = actions ? coordinatorAction(step) : null;
  const detail = step.thinking?.text ?? [tool?.command ?? (tool ? null : step.call?.text), step.result?.text].filter(Boolean).join("\n\n");
  // Only a step the agent is on spins; a call whose result never came is just left open.
  const running = step.status === "running" && live === "working";
  const at = stepTime(step);
  const state = running ? "running" : step.status === "error" ? "failed" : "done";
  return (
    <div className={"tx-step" + (step.status === "error" ? " error" : "") + (kind === "agent" ? " tx-lane" : "") + rise(step.key, freshAfter)} data-state={state}>
      <button className="tx-step-row" aria-expanded={open} onClick={() => setOpen(!open)} disabled={!detail}>
        {at && <time className="tx-step-time" dateTime={at.iso}>{at.label}</time>}
        <span className="tx-rail-dot" aria-hidden="true" />
        <Icon kind={kind} />
        <span className={"tx-step-title" + (running ? " shimmer" : "")}>{stepTitle(step)}</span>
        {step.status === "error" && <span className="tx-step-badge failed">Failed</span>}
        {running && <span className="tx-step-badge running">Running</span>}
        {tool?.additions !== undefined && <span className="adds">+{tool.additions}</span>}
        {tool?.deletions !== undefined && tool.deletions > 0 && <span className="dels">−{tool.deletions}</span>}
        <span className="tx-step-status">{running ? <span className="spinner" aria-label="running" />
          : step.status === "running" && live === "listening" ? <span className="tx-listen" aria-label="listening" />
          : step.status === "error" ? <Icon kind="cross" /> : null}</span>
      </button>
      {action ? <ActionCard id={step.key} action={action} /> : tool?.diff?.length ? <DiffCard tool={tool} /> : null}
      {open && detail && <pre className="tx-detail">{detail}{step.result?.truncated ? "\n…" : ""}</pre>}
    </div>
  );
}

/** When the step started, as the harness recorded it. */
function stepTime(s: Step): { iso: string; label: string } | null {
  const ts = s.call?.ts ?? s.thinking?.ts ?? s.result?.ts;
  if (!ts) return null;
  const d = new Date(ts);
  return Number.isNaN(d.getTime()) ? null : { iso: ts, label: d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }) };
}

/** A worker the coordinator started, or a question it put to the person, linking to where it is answered. */
function ActionCard({ id, action }: { id: number; action: CoordinatorAction }) {
  const { freshAfter, project } = useTranscript();
  // The decision a hold filed: the newest asked by that worker in this project.
  const held = useStore((s) => action.kind === "decision" && project
    ? Object.values(s.decisions).filter((d) => d.project_id === project && d.task_id === action.task)
      .sort((x, y) => y.opened_at.localeCompare(x.opened_at))[0]?.id
    : undefined);
  if (action.kind === "ask") return <AskCard id={id} action={action} />;
  if (action.kind === "artifact") return <PublishedCard id={id} action={action} />;
  if (action.kind === "split") return <SplitCard id={id} action={action} />;
  if (action.kind === "transfer") return <TransferCard id={id} action={action} />;
  const decision = action.kind === "decision";
  return (
    <div className={"tx-action tx-action-" + action.kind + rise(id, freshAfter)} data-testid="coordinator-action">
      <Icon kind={decision ? "decision" : "agent"} />
      <div className="tx-action-body">
        <div className="tx-action-head">
          <span>{actionTitle(action)}</span>
          <span className="ellipsis"><BeadText text={action.task} project={project} /></span>
        </div>
        {decision && action.reason && <div className="tx-action-reason"><BeadText text={action.reason} project={project} /></div>}
        {decision && project && <a className="tx-action-link" href={href({ name: "decisions", project, id: held })}>Open decision</a>}
      </div>
    </div>
  );
}

/** A plan to split the project, opening its review. */
function SplitCard({ id, action }: { id: number; action: SplitAction }) {
  const { freshAfter, project } = useTranscript();
  return (
    <div className={"tx-action tx-action-split flex-wrap" + rise(id, freshAfter)} data-testid="split-proposed">
      <div className="tx-action-body basis-60">
        <Fit as="strong" lines={2} className="font-semibold">Split into {listed(action.teams)}</Fit>
        <span className="tx-action-reason">
          {plural(action.issues, "issue")}, {plural(action.memories, "memory", "memories")} and {plural(action.files, "library file")} go to teams.
          {action.blocked > 0 && ` ${plural(action.blocked, "thing is", "things are")} in the way.`}
        </span>
      </div>
      {project && <ButtonLink kind="primary" href={href({ name: "split", project })}>Review the plan</ButtonLink>}
    </div>
  );
}

/** A plan to hand work over or merge the project, opening its review. */
function TransferCard({ id, action }: { id: number; action: TransferAction }) {
  const { freshAfter, project } = useTranscript();
  return (
    <div className={"tx-action tx-action-split flex-wrap" + rise(id, freshAfter)} data-testid="transfer-proposed">
      <div className="tx-action-body basis-60">
        <Fit as="strong" lines={2} className="font-semibold">{action.merge ? "Merge into" : "Hand work to"} {action.to}</Fit>
        <span className="tx-action-reason">
          {amounts(action)}. {action.blocked > 0 ? `${plural(action.blocked, "thing is", "things are")} in the way.` : "Nothing is in the way."}
        </span>
      </div>
      {project && <ButtonLink kind="primary" href={href({ name: "transfer", project })}>Review the plan</ButtonLink>}
    </div>
  );
}

/** An artifact the coordinator published: its card, opening it beside the coordinator. */
function PublishedCard({ id, action }: { id: number; action: ArtifactAction }) {
  const { freshAfter, project } = useTranscript();
  const a = useStore((s) => (project ? artifactBySlug(s.artifacts, project, action.slug) : undefined));
  if (!project) return null;
  const r = artifactRef(project, action.slug, a, action.title);
  return (
    <div className={"tx-action tx-action-artifact" + rise(id, freshAfter)} data-testid="coordinator-action">
      <div className="tx-action-head"><span>{actionTitle(action)}</span></div>
      <ObjectRef kind="artifact" tag={r.tag} title={r.title} status={r.status} href={r.href} testid="artifact-ref" />
    </div>
  );
}

/** The decision an `ask_user` call filed: by its number, else the newest with the same question. */
export function findAsked(decisions: Record<string, Decision>, project: string | undefined, a: AskAction): Decision | null {
  if (!project) return null;
  const mine = Object.values(decisions).filter((d) => d.project_id === project);
  if (a.number !== undefined) {
    const d = mine.find((d) => d.number === a.number);
    if (d) return d;
  }
  return mine.filter((d) => d.question.trim() === a.question).sort((x, y) => y.opened_at.localeCompare(x.opened_at))[0] ?? null;
}

/**
 * A question the coordinator asked with `ask_user`: the decision itself, answered in
 * place with one tap, or as the coordinator asked it while the decision is on its way.
 */
function AskCard({ id, action }: { id: number; action: AskAction }) {
  const { freshAfter, project } = useTranscript();
  const decision = useStore((s) => findAsked(s.decisions, project, action));
  const names = useBeadNames(project);
  const short = useMemo(() => shortIdsIn([action.question, action.context, ...action.options.map((o) => o.label)], names), [action, names]);
  return (
    <div className={"tx-ask" + rise(id, freshAfter)} data-testid="coordinator-ask">
      <div className="tx-ask-head"><Icon kind="decision" /><span>{actionTitle(action)}</span></div>
      {decision ? <DecisionCard d={decision} size="inline" /> : (
        <article className="dc dc-inline" data-testid="decision-card">
          <span className="dc-meta">{action.number ? `D-${action.number}` : "Decision"} · asked by the coordinator</span>
          <div className="dc-q"><BeadText text={action.question} project={project} link /></div>
          {action.context && <p className="dc-context clamp"><BeadText text={action.context} project={project} link /></p>}
          {action.options.length > 0 && (
            <ul className="tx-ask-options">
              {action.options.map((o) => (
                <li key={o.label} title={o.consequence ?? undefined}>
                  <BeadText text={o.label} project={project} short={short} />{o.label === action.recommended && <span className="faint"> · recommended</span>}
                </li>
              ))}
            </ul>
          )}
          {project && <a className="tx-action-link" href={href({ name: "decisions", project })}>Open decisions</a>}
        </article>
      )}
    </div>
  );
}
