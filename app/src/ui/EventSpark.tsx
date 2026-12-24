// How much happened over a stretch of time, as a row of small bars: a night of work in a recap, or
// how many tasks waited in the queue. Quiet bars are neutral; a bar takes a colour only when
// something in it needs you or went wrong, and its tooltip says so in words.
import React from "react";
import { cx } from "./cx";

export interface SparkBar {
  n: number;
  /** The most important thing in the bar. */
  state?: "needs" | "failed" | "warn";
  /** Its tooltip: "2:00 to 2:20 AM, 6 events, 1 failed". */
  label?: string;
}

const FILL = { needs: "bg-violet", failed: "bg-red", warn: "bg-yellow" } as const;

export function EventSpark({ bars, label, from, to, threshold, height = 48, testid }: {
  bars: SparkBar[];
  /** What the bars say, for screen readers: "31 events while you were away". */
  label: string;
  /** Words under the ends: "9:40 PM", "7:55 AM". */
  from?: string; to?: string;
  /** A dashed line at this value, with what it means. */
  threshold?: { at: number; label: string };
  height?: number; testid?: string;
}) {
  const max = Math.max(1, threshold?.at ?? 0, ...bars.map((b) => b.n));
  return (
    <figure className="m-0 flex min-w-0 flex-col gap-1 font-sans" data-testid={testid}>
      <div role="img" aria-label={label} style={{ height }} className="relative flex items-end gap-px border-0 border-b border-solid border-line">
        {threshold && <span aria-hidden="true" title={threshold.label} className="absolute inset-x-0 border-0 border-t border-dashed border-yellow" style={{ bottom: `${(threshold.at / max) * 100}%` }} />}
        {bars.map((b, i) => (
          <span key={i} title={b.label} className="flex h-full min-w-0 flex-1 items-end">
            <span className={cx("w-full rounded-t-[2px]", b.state ? FILL[b.state] : b.n ? "bg-faint" : "bg-surface-3")}
              style={{ height: b.n ? `${Math.max(12, (b.n / max) * 100)}%` : 2 }} />
          </span>
        ))}
      </div>
      {(from || to || threshold) && (
        <figcaption className="flex gap-2 text-xs text-faint tabular-nums">
          <span>{from}</span>{threshold && <span className="mx-auto min-w-0 truncate">{threshold.label}</span>}<span className={threshold ? undefined : "ml-auto"}>{to}</span>
        </figcaption>
      )}
    </figure>
  );
}
