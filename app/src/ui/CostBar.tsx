// What a whole is made of, step by step: each step is a bar that starts where the one before it ended,
// split by kind (what the tokens of a turn were, what each model cost). Read down the rows it is a
// waterfall that ends at the total. Spending is not a state, so a bar is never green or red.
import React from "react";
import { cx } from "./cx";

/** Kinds take these in order, so the same kind has the same colour in every bar beside its CostKey. */
export const COST_FILL = ["bg-blue", "bg-violet", "bg-blue/45", "bg-faint", "bg-dim"] as const;

export interface CostSegment {
  /** Which kind it is: its place in the CostKey. */
  kind: number;
  value: number;
  /** Its tooltip: "Output, 12k tokens, $0.61". */
  label: string;
}

export function CostBar({ segments, max, start = 0, value, label, className, testid }: {
  segments: CostSegment[];
  /** The whole the bar is measured against, in the segments' unit. */
  max: number;
  /** Where the bar starts: the sum of the steps before it. */
  start?: number;
  /** The amount as shown: "$1.84". */
  value: React.ReactNode;
  /** What it says for screen readers: "The brief, $1.84". */
  label: string;
  className?: string; testid?: string;
}) {
  const at = (n: number) => (max > 0 ? Math.min(100, Math.max(0, (n / max) * 100)) : 0);
  const total = segments.reduce((n, s) => n + s.value, 0);
  return (
    <div className={cx("flex min-w-0 items-center gap-2.5 font-sans", className)} data-testid={testid}>
      <div role="img" aria-label={label} className="relative h-3 min-w-[80px] flex-1 rounded-s bg-surface-3">
        <div className="absolute inset-y-0 flex min-w-[3px] overflow-hidden rounded-s" style={{ left: `min(${at(start)}%, calc(100% - 3px))`, width: `${at(total)}%` }}>
          {segments.filter((s) => s.value > 0).map((s) => (
            <span key={s.kind} title={s.label} className={cx("h-full", COST_FILL[s.kind % COST_FILL.length])} style={{ width: `${(s.value / total) * 100}%` }} />
          ))}
        </div>
      </div>
      <span className="w-14 flex-none text-right text-s text-fg tabular-nums">{value}</span>
    </div>
  );
}

/** What each colour in the CostBars beside it stands for, with its total. */
export function CostKey({ kinds, testid }: { kinds: { label: string; value?: React.ReactNode }[]; testid?: string }) {
  return (
    <ul className="m-0 flex list-none flex-wrap gap-x-4 gap-y-1 p-0 font-sans text-s text-dim" data-testid={testid}>
      {kinds.map((k, i) => (
        <li key={k.label} className="flex items-center gap-1.5">
          <span aria-hidden="true" className={cx("h-2.5 w-2.5 flex-none rounded-[2px]", COST_FILL[i % COST_FILL.length])} />
          {k.label}{k.value !== undefined && <span className="text-fg tabular-nums">{k.value}</span>}
        </li>
      ))}
    </ul>
  );
}
