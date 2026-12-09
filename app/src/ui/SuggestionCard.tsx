// What an agent proposes, with the buttons that do it. Nothing happens until the person presses one.
// The label says "Suggested"; the body says the action in one sentence; at most one primary button.
import React from "react";
import { cx } from "./cx";

export function SuggestionCard({ label = "Suggested", children, actions, className, testid = "suggestion" }: {
  label?: string; children: React.ReactNode; actions?: React.ReactNode; className?: string; testid?: string;
}) {
  return (
    <div className={cx("flex flex-col gap-2 rounded-m border border-violet/40 bg-violet/10 px-3 py-2.5", className)} data-testid={testid}>
      <span className="text-xs font-semibold text-violet">{label}</span>
      <div className="text-m text-fg">{children}</div>
      {actions && <div className="flex flex-wrap gap-1.5">{actions}</div>}
    </div>
  );
}
