// One step on a rail (a state shape, what happened, when), and a Trail that stacks them under a
// label. In a side chat, the trail shows what the coordinator did about a brief.
import React from "react";
import { cx } from "./cx";
import { StateShape, STATE_WORD, type PillState } from "./StatePill";

export function StepRow({ state, title, detail, when, className }: {
  state: PillState; title: React.ReactNode; detail?: React.ReactNode; when?: React.ReactNode; className?: string;
}) {
  return (
    <li className={cx("ui-step relative grid min-h-[30px] grid-cols-[minmax(0,1fr)_auto] items-center gap-2 text-s text-fg", className)}>
      <StateShape state={state} className="ui-step-shape" />
      <span className="flex min-w-0 flex-col">
        <span>{title}</span>
        {detail && <span className="text-xs text-dim">{detail}</span>}
      </span>
      {when && <span className="font-mono text-xs text-dim">{when}</span>}
      <span className="ui-sr">{STATE_WORD[state]}</span>
    </li>
  );
}

export interface TrailItem { state: PillState; title: React.ReactNode; detail?: React.ReactNode; when?: React.ReactNode }

export function Trail({ label, steps, className, testid }: { label?: string; steps: TrailItem[]; className?: string; testid?: string }) {
  if (!steps.length) return null;
  return (
    <section className={cx("flex flex-col gap-1", className)} aria-label={label ?? "Trail"} data-testid={testid}>
      {label && <span className="text-xs font-semibold uppercase tracking-wide text-dim">{label}</span>}
      <ol className="m-0 ml-1 flex list-none flex-col border-0 border-l border-solid border-line-2 py-0 pr-0 pl-3.5">
        {steps.map((s, i) => <StepRow key={i} {...s} />)}
      </ol>
    </section>
  );
}
