// One or two words stuck to a title: "Commits to project repo", "Recommended". Not a button.
import React from "react";
import { cx } from "./cx";

// The design system's Badge (docs/design-system): action for news or a change, agent for what an agent did.
export type BadgeTone = "neutral" | "action" | "agent";

const TONE: Record<BadgeTone, string> = {
  neutral: "bg-selection-strong text-dim",
  action: "bg-accent text-on-tone",
  agent: "bg-violet text-on-tone",
};

export function Badge({ tone = "neutral", children, testid }: { tone?: BadgeTone; children: React.ReactNode; testid?: string }) {
  return (
    <span data-testid={testid}
      className={cx("inline-flex h-[18px] shrink-0 items-center whitespace-nowrap rounded-s px-1.5 font-sans text-[11px] font-semibold", TONE[tone])}>
      {children}
    </span>
  );
}
