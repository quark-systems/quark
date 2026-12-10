// A pill that filters a list, with its count. Pressed shows the filter is on; the count is tabular so a
// row of chips does not jitter as numbers change. Several chips in a row act as one filter set.
import React from "react";
import { cx } from "./cx";
import { showFullTextWhenCut } from "./Fit";

export function FilterChip({ label, count, selected, onClick, testid }: {
  label: string; count?: number; selected?: boolean; onClick?: () => void; testid?: string;
}) {
  return (
    <button type="button" aria-pressed={!!selected} onClick={onClick} data-testid={testid} onMouseEnter={showFullTextWhenCut}
      className={cx(
        // Long text: a chip is one line at most 240px wide; its label truncates, the count never does.
        "inline-flex h-7 max-w-[240px] shrink-0 cursor-pointer items-center gap-1.5 rounded-full border px-3 font-sans text-s transition-colors",
        "focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent",
        selected ? "border-line-2 bg-selection-strong text-fg" : "border-line bg-transparent text-dim hover:bg-selection hover:text-fg",
      )}>
      <span className="min-w-0 truncate">{label}</span>
      {count !== undefined && <span className="shrink-0 font-mono text-xs tabular-nums text-dim">{count}</span>}
    </button>
  );
}
