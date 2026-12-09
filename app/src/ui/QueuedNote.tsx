// A message waiting for its recipient to be ready: the coordinator's turn to end, or a worker's
// next tool boundary. Queued is a dashed card with Send now, Edit and Cancel; failed offers Retry.
import React from "react";
import { Button } from "./button";
import { cx } from "./cx";
import { StatePill } from "./StatePill";

export type QueuedState = "queued" | "sending" | "delivered" | "failed";

export function QueuedNote({ state = "queued", note, onSendNow, onEdit, onCancel, children, className, testid = "queued-note" }: {
  state?: QueuedState; note?: React.ReactNode; onSendNow?: () => void; onEdit?: () => void; onCancel?: () => void;
  children: React.ReactNode; className?: string; testid?: string;
}) {
  const pill = state === "delivered" ? { s: "done" as const, l: "Delivered" } : state === "failed" ? { s: "failed" as const, l: "Not delivered" }
    : { s: "queued" as const, l: state === "sending" ? "Sending" : "Queued" };
  return (
    <div className={cx("flex flex-col gap-1.5 rounded-m border bg-surface-1 px-2.5 py-2 text-m text-fg",
      state === "delivered" ? "border-line" : state === "failed" ? "border-red/50" : "border-dashed border-line-2", className)} data-testid={testid}>
      <div>{children}</div>
      <div className="flex flex-wrap items-center gap-2 text-s">
        <StatePill state={pill.s} label={pill.l} />
        {note && <span className="text-dim">{note}</span>}
        {(state === "queued" || state === "failed") && (
          <span className="ml-auto flex gap-0.5">
            {onSendNow && <Button kind="quiet" onClick={onSendNow}>{state === "failed" ? "Retry" : "Send now"}</Button>}
            {onEdit && <Button kind="quiet" onClick={onEdit}>Edit</Button>}
            {onCancel && <Button kind="quiet" onClick={onCancel}>Cancel</Button>}
          </span>
        )}
      </div>
    </div>
  );
}
