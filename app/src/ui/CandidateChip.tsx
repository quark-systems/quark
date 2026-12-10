// Dispatch candidates as values, not controls (docs/design-system: CandidateChip, CandidateSet).
// A chip is one candidate on one line: the harness mark, the model (mono, which gives way first
// when space runs out), the effort, then only what is set away from its default. Clicking it opens
// its editor. A CandidateSet lays a rule's chips out the way the rule picks between them: a chain
// in try order for an ordered rule, an unordered pool for a quota-balanced one.
import React from "react";
import { cx } from "./cx";
import { Icon } from "./Icon";
import { showFullTextWhenCut } from "./Fit";

export interface CandidateChipProps extends Omit<React.ButtonHTMLAttributes<HTMLButtonElement>, "children"> {
  /** The harness mark, 16px. */
  mark: React.ReactNode;
  /** The model, or the harness name when it picks its own model. */
  text: string;
  /** Mono for a model id; plain for a harness name. */
  mono?: boolean;
  /** The effort, when one is set. */
  effort?: string | null;
  /** Set away from the default: an account pool, a quota floor. */
  tags?: React.ReactNode[];
  /** Quota left, 0–100, shown as a short bar: for a pool, where it decides the pick. */
  quotaLeft?: number | null;
  /** Something is wrong with it; the sentence is in its editor and the tooltip. */
  problem?: string | null;
  /** Its editor is open. */
  open?: boolean;
  /** A test chose it. */
  chosen?: boolean;
  testid?: string;
}

/** One candidate as a clickable chip. */
export const CandidateChip = React.forwardRef<HTMLButtonElement, CandidateChipProps>(function CandidateChip(
  { mark, text, mono = true, effort, tags, quotaLeft, problem, open, chosen, testid, className, onMouseEnter, ...props }, ref,
) {
  return (
    <button ref={ref} type="button" {...props} data-testid={testid} aria-invalid={problem ? true : undefined}
      onMouseEnter={(e) => { showFullTextWhenCut(e); onMouseEnter?.(e); }}
      className={cx(
        "inline-flex h-8 min-w-0 max-w-[280px] cursor-pointer items-center gap-1.5 rounded-l border bg-surface-1 px-2 font-sans text-control text-fg",
        "transition-colors hover:bg-selection focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent",
        open || chosen ? "border-accent" : problem ? "border-red" : "border-line-2",
        open && "ring-1 ring-accent",
        className,
      )}>
      <span className="inline-flex shrink-0 items-center">{mark}</span>
      <span className={cx("min-w-0 truncate", mono ? "font-mono text-s" : "")}>{text}</span>
      {effort && <span className="shrink-0 text-s text-dim">{effort}</span>}
      {tags?.map((t, i) => <span key={i} className="inline-flex shrink-0 items-center gap-1 text-s text-dim">{t}</span>)}
      {quotaLeft != null && (
        <span className="inline-flex shrink-0 items-center gap-1 text-s text-dim" data-testid="candidate-quota">
          <span className="inline-block h-1 w-5 overflow-hidden rounded-full bg-surface-3" aria-hidden="true">
            <span className={cx("block h-full", quotaLeft < 20 ? "bg-red" : quotaLeft < 40 ? "bg-yellow" : "bg-green")}
              style={{ width: `${Math.max(0, Math.min(100, quotaLeft))}%` }} />
          </span>
          {Math.round(quotaLeft)}%
        </span>
      )}
      {problem && <span className="size-2 shrink-0 rounded-[2px] bg-red" role="img" aria-label="Has a problem" />}
    </button>
  );
});

/** A quota floor as a chip tag: a gauge and the percent. */
export function FloorTag({ percent }: { percent: number }) {
  return (
    <>
      <svg width="13" height="13" viewBox="0 0 16 16" aria-hidden="true" className="shrink-0">
        <path d="M2.5 11a5.5 5.5 0 0 1 11 0M8 11l2.5-3" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
      </svg>
      <span>{percent}%</span>
    </>
  );
}

/** A rule's candidates: a chain in try order, or a pool the quota decides between. */
export function CandidateSet({ mode, items, add, label, testid }: {
  mode: "ordered" | "pool";
  /** The chips, in the rule's order. */
  items: React.ReactNode[];
  /** The add button, last in the set. */
  add?: React.ReactNode;
  /** The set's accessible name, e.g. "Trivial candidates". */
  label: string;
  testid?: string;
}) {
  const pool = mode === "pool";
  return (
    <div role="list" aria-label={label} data-testid={testid} data-mode={mode}
      className={cx("flex min-w-0 flex-wrap items-center", pool ? "gap-1.5 rounded-l border border-dashed border-line-2 px-2 py-1.5" : "gap-x-0.5 gap-y-1.5")}>
      {pool && <span className="basis-full font-sans text-s text-dim">Takes whichever has the most quota left. Order doesn't matter.</span>}
      {items.map((it, i) => (
        <span role="listitem" key={i} className="inline-flex min-w-0 max-w-full items-center gap-0.5">
          {it}
          {!pool && i < items.length - 1 && <span className="inline-flex shrink-0 text-faint" aria-hidden="true"><Icon name="chevron-right" size={14} /></span>}
        </span>
      ))}
      {add && <span className={cx("inline-flex shrink-0", !pool && items.length > 0 && "ml-1")}>{add}</span>}
    </div>
  );
}
