// How full something is that can run out: a node's CPU, memory or disk, a worker's memory against
// its limit. Unlike UsageBar (an amount, never a state), a Meter is a state: it turns yellow at
// `warnAt` and red at `critAt`, and the percent is always written beside it, so it reads without color.
import React from "react";
import { cx } from "./cx";

export type MeterLevel = "ok" | "warn" | "crit";

/** Which level a percent is at, for the Meter's thresholds. */
export function meterLevel(percent: number, warnAt = 80, critAt = 90): MeterLevel {
  return percent >= critAt ? "crit" : percent >= warnAt ? "warn" : "ok";
}

const FILL: Record<MeterLevel, string> = { ok: "bg-blue", warn: "bg-yellow", crit: "bg-red" };

export function Meter({ percent, label, warnAt = 80, critAt = 90, compact, className, testid }: {
  /** 0 to 100; null when it isn't known (shown as a dash). */
  percent: number | null;
  /** What is measured and of what, for screen readers: "Memory, node-a1". */
  label: string;
  warnAt?: number;
  critAt?: number;
  /** Drop the minimum width, for a drawer or a card. */
  compact?: boolean;
  className?: string;
  testid?: string;
}) {
  const known = percent !== null && isFinite(percent);
  const p = known ? Math.max(0, Math.min(100, Math.round(percent))) : 0;
  const level = meterLevel(p, warnAt, critAt);
  return (
    <div className={cx("flex items-center gap-2 font-sans", compact ? "min-w-0" : "min-w-[120px]", className)} data-testid={testid} data-level={known ? level : undefined}>
      <div role="meter" aria-label={label} aria-valuemin={0} aria-valuemax={100} aria-valuenow={known ? p : undefined}
        aria-valuetext={known ? `${p}%${level === "ok" ? "" : level === "warn" ? ", high" : ", critical"}` : "Not known"}
        className="h-1.5 min-w-[40px] flex-1 overflow-hidden rounded-full bg-surface-3">
        {known && <div className={cx("h-full rounded-full", FILL[level])} style={{ width: `${p}%` }} />}
      </div>
      <span className="w-9 flex-none text-right text-s text-fg tabular-nums" aria-hidden="true">{known ? `${p}%` : "—"}</span>
    </div>
  );
}
