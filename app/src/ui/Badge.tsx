// One or two words stuck to a title: "Commits to project repo", "Recommended". Not a button.
import React from "react";
import { cx } from "./cx";

export type BadgeTone = "neutral" | "accent" | "agent";

const TONE: Record<BadgeTone, string> = {
  neutral: "border-line-2 text-dim",
  accent: "border-accent/50 text-fg",
  agent: "border-violet/50 text-fg",
};

export function Badge({ tone = "neutral", children, testid }: { tone?: BadgeTone; children: React.ReactNode; testid?: string }) {
  return (
    <span data-testid={testid}
      className={cx("inline-flex h-5 shrink-0 items-center whitespace-nowrap rounded-full border bg-transparent px-2 font-sans text-xs", TONE[tone])}>
      {children}
    </span>
  );
}
