// Numbers on the Usage page: a tile for one figure, and a bar for one row's share of the largest.
// Usage is not a state, so neither is ever green or red; a tile for something that can run out
// (a node's memory) takes a `level` and a Meter instead.
import React from "react";
import { UsageMeter } from "./UsageMeter";
import { cx } from "./cx";

/** One figure with its label and a line of context: "Runtime hours", "412 h", "12% more than November". */
export function StatTile({ label, value, context, level, children, testid }: {
  label: string; value: React.ReactNode; context?: React.ReactNode;
  /** A tile for something that can run out (memory, disk) outlines itself when high or critical. */
  level?: "warn" | "crit";
  /** Under the context: a Meter, or a line more. */
  children?: React.ReactNode;
  testid?: string;
}) {
  return (
    <div data-testid={testid} data-level={level} className={cx("flex min-w-0 flex-col gap-0.5 rounded-l border bg-surface-1 px-4 py-3.5 font-sans", level === "crit" ? "border-red/60" : level === "warn" ? "border-yellow" : "border-line")}>
      <span className="truncate text-xs font-semibold tracking-[0.04em] text-faint uppercase">{label}</span>
      <span className="truncate text-[22px] leading-[1.3] font-semibold text-fg tabular-nums">{value}</span>
      {context && <span className="text-s text-dim wrap-anywhere">{context}</span>}
      {children}
    </div>
  );
}

/** A row's amount as a bar against `max` (the largest row), with the amount in words on the right. */
export function UsageBar({ used, max, value, label, testid }: {
  used: number; max: number;
  /** The amount as shown: "148 h". */
  value: string;
  /** What is measured and for whom, for screen readers: "Runtime hours, Sam Rivera". */
  label: string;
  testid?: string;
}) {
  return (
    <div className="flex min-w-0 items-center gap-2.5 font-sans" data-testid={testid}>
      <div className="min-w-[60px] flex-1"><UsageMeter used={used} max={max} label={label} /></div>
      <span className="w-14 flex-none text-right text-s text-fg tabular-nums">{value}</span>
    </div>
  );
}
