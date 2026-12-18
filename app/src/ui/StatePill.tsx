// One state vocabulary for everything that waits, runs or finishes: a shape and a word, so it reads
// without color. Busy is a dot (it pulses), needs you a diamond, warning a triangle, done a ring, queued a dashed ring,
// failed a square, idle a flat dot. Text stays the normal color; the border and shape carry the tone.
import React from "react";
import { cx } from "./cx";
import { showFullTextWhenCut } from "./Fit";

export type PillState = "busy" | "needs" | "warn" | "done" | "queued" | "failed" | "idle";

export const STATE_WORD: Record<PillState, string> = {
  busy: "Busy", needs: "Needs you", warn: "Warning", done: "Done", queued: "Queued", failed: "Failed", idle: "Idle",
};

/** The state's shape alone, for tight rows. Decorative: say the state in words beside it. */
export function StateShape({ state, className }: { state: PillState; className?: string }) {
  return <span className={cx("ui-shape", `ui-shape-${state}`, className)} aria-hidden="true" />;
}

const BORDER: Record<PillState, string> = {
  busy: "border-blue/40", needs: "border-violet/50", warn: "border-yellow/60", done: "border-green/40", queued: "border-line-2 border-dashed",
  failed: "border-red/50", idle: "border-line-2",
};

/** A state as a pill: its shape and a word. `label` says it more exactly in the same state (Delivered, Held 12:40). */
export function StatePill({ state, label, className, testid }: { state: PillState; label?: string; className?: string; testid?: string }) {
  return (
    <span className={cx("inline-flex h-[22px] max-w-[240px] flex-none items-center gap-1.5 whitespace-nowrap rounded-full border px-2 text-s text-fg", BORDER[state], className)}
      data-testid={testid} data-state={state} onMouseEnter={showFullTextWhenCut}>
      <StateShape state={state} /><span className="min-w-0 truncate">{label ?? STATE_WORD[state]}</span>
    </span>
  );
}
