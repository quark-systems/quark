// Who is running where: one row per account (or host) with a slot for each worker on it. A row that
// cannot take another worker says why and turns amber; free slots show only where there is a limit.
import React from "react";
import { cx } from "./cx";
import { Fit } from "./Fit";
import type { PillState } from "./StatePill";

export interface Slot {
  /** The worker, for its tooltip and screen readers: "Fix the parser, needs you". */
  label: string;
  state: PillState;
  href?: string;
}

const FILL: Record<PillState, string> = {
  busy: "bg-blue", needs: "bg-violet", warn: "bg-yellow", failed: "bg-red", done: "bg-green", queued: "bg-faint", idle: "bg-dim",
};
const CELL = "h-4 w-7 flex-none rounded-s";

export function SlotTrack({ label, mark, slots, free = 0, note, held, testid }: {
  /** The account or host: "Claude Code, Work". */
  label: string;
  mark?: React.ReactNode;
  slots: Slot[];
  /** Empty slots after the taken ones, where a limit says how many there are. */
  free?: number;
  /** On the right: how many, what is left, or why it takes no more. */
  note?: React.ReactNode;
  /** It takes no new worker now; `note` says why. */
  held?: boolean;
  testid?: string;
}) {
  return (
    <div role="group" aria-label={label} data-testid={testid} data-held={held || undefined}
      className={cx("flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1.5 rounded-m border px-3 py-2 font-sans text-control", held ? "border-yellow/60 bg-yellow/8" : "border-line bg-surface-2")}>
      <span className="flex min-w-0 basis-[180px] items-center gap-2 text-fg">{mark}<Fit>{label}</Fit></span>
      <span className="flex min-w-0 flex-1 flex-wrap gap-1">
        {slots.map((s, i) => s.href
          ? <a key={i} href={s.href} title={s.label} aria-label={s.label} className={cx(CELL, FILL[s.state], "hover:outline-2 hover:outline-offset-1 hover:outline-line-2 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent")} />
          : <span key={i} role="img" title={s.label} aria-label={s.label} className={cx(CELL, FILL[s.state])} />)}
        {Array.from({ length: free }, (_, i) => <span key={`free-${i}`} aria-hidden="true" className={cx(CELL, "border border-dashed border-line-2")} />)}
      </span>
      {note && <span className={cx("text-s wrap-anywhere", held ? "text-yellow" : "text-dim")}>{note}</span>}
    </div>
  );
}
