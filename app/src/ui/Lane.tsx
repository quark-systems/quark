// A lane groups cards that are in the same state (Needs you, Running, Failed, Done), and a LaneCard is
// one thing in it: what kind it is, whose project, what it says, who is on it, and what you can do
// about it right there. The inbox, the recap and the dispatch queue are built from these two.
import React from "react";
import { cx } from "./cx";
import { Fit } from "./Fit";
import { StateShape, STATE_WORD, type PillState } from "./StatePill";

export function Lane({ state, title, count, empty, children, framed = true, className, testid }: {
  state: PillState; title: string;
  /** How many, in words when a number alone is not enough: "1 failed · 9 done". */
  count?: React.ReactNode;
  /** Shown when there are no children. */
  empty?: React.ReactNode;
  children?: React.ReactNode;
  /** Its own bordered column. Off inside a panel that already has a border. */
  framed?: boolean;
  className?: string; testid?: string;
}) {
  const none = React.Children.toArray(children).length === 0;
  return (
    <section aria-label={title} data-testid={testid}
      className={cx("flex min-w-0 flex-col gap-2.5 font-sans", framed && "rounded-l border border-line bg-surface-1 p-3", className)}>
      <h2 className="m-0 flex items-center gap-2 text-xs font-semibold tracking-[0.04em] text-faint uppercase">
        <StateShape state={state} /><span className="min-w-0 truncate">{title}</span>
        {count !== undefined && <span className="ml-auto flex-none font-normal tracking-normal normal-case tabular-nums">{count}</span>}
      </h2>
      {none ? <p className="m-0 text-s text-dim">{empty ?? "Nothing here."}</p> : children}
    </section>
  );
}

// Only what waits on you or went wrong gets a tinted ground; the rest stays quiet.
const GROUND: Partial<Record<PillState, string>> = {
  needs: "border-violet/40 bg-violet/8", failed: "border-red/40 bg-red/8", warn: "border-yellow/40 bg-yellow/8",
};
const KIND_TEXT: Partial<Record<PillState, string>> = { needs: "text-violet", failed: "text-danger-fg", warn: "text-yellow" };

export function LaneCard({ state, kind, project, when, title, detail, href, actions, error, children, testid }: {
  state: PillState;
  /** What it is, in one word: Decision, Prompt, Memory, Running, Failed. */
  kind: string;
  /** A ProjectLabel, when the lane mixes projects. */
  project?: React.ReactNode;
  when?: React.ReactNode;
  title: React.ReactNode;
  /** Who is on it, or why it waits. */
  detail?: React.ReactNode;
  /** Where the title goes. */
  href?: string;
  /** Buttons that settle it here; one primary at most. */
  actions?: React.ReactNode;
  error?: string | null;
  /** Between the detail and the buttons, such as a Trail of its last steps. */
  children?: React.ReactNode;
  testid?: string;
}) {
  return (
    <article data-testid={testid} data-state={state}
      className={cx("flex min-w-0 flex-col gap-1.5 rounded-m border px-3 py-2.5 font-sans text-control text-fg", GROUND[state] ?? "border-line bg-surface-2")}>
      <div className="flex min-w-0 items-center gap-2 text-s text-dim">
        <span className={cx("flex-none rounded-s bg-surface-3 px-1.5 font-mono text-xs", KIND_TEXT[state] ?? "text-dim")}>{kind}</span>
        {project && <span className="flex min-w-0">{project}</span>}
        {when && <span className="ml-auto flex-none">{when}</span>}
        <span className="ui-sr">{STATE_WORD[state]}</span>
      </div>
      {href
        ? <a href={href} className="flex min-w-0 text-fg no-underline hover:underline focus-visible:outline-2 focus-visible:outline-accent"><Fit lines={3}>{title}</Fit></a>
        : <Fit as="div" lines={3}>{title}</Fit>}
      {detail && <Fit as="div" lines={2} className="text-s text-dim">{detail}</Fit>}
      {children}
      {actions && <div className="mt-0.5 flex flex-wrap items-center gap-1.5">{actions}</div>}
      {error && <p role="alert" className="m-0 text-s text-danger-fg wrap-anywhere">{error}</p>}
    </article>
  );
}
