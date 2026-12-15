// What a list shows when it has nothing: what is missing, one line on what makes it appear, and
// one button that does it. No pictures. A list filtered down to nothing says so and offers
// "Clear filters" instead.
import React from "react";

export function EmptyState({ title, children, action, testid }: {
  /** What is missing: "No projects yet". */
  title: string;
  /** Why, or what makes it appear. One line. */
  children?: React.ReactNode;
  action?: React.ReactNode;
  testid?: string;
}) {
  return (
    <div data-testid={testid} className="flex min-w-0 flex-col items-center gap-1.5 px-4 py-9 text-center font-sans text-control text-dim">
      <b className="text-[15px] font-semibold text-fg wrap-anywhere">{title}</b>
      {children && <span className="max-w-[420px] wrap-anywhere">{children}</span>}
      {action && <div className="pt-2.5">{action}</div>}
    </div>
  );
}
