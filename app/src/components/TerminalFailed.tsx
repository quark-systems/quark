// In place of a terminal that didn't open, or a shell that was cut off: why, and Retry. After an update only a reload helps,
// which the bar over the screen offers.
import React from "react";
import type { TermHandle } from "../terminal";
import { Button, EmptyState } from "../ui";

export function TerminalFailed({ h, onRetry }: { h: TermHandle | null; onRetry: () => void }) {
  return (
    <div role="alert" className="flex min-h-0 flex-1 flex-col justify-center overflow-auto">
      <EmptyState title={h?.adapter ? "The terminal stopped" : "The terminal didn't open"} testid="terminal-failed" action={<Button onClick={onRetry}>Retry</Button>}>
        {h?.error}
      </EmptyState>
    </div>
  );
}
