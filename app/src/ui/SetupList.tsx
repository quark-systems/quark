// The first-run list on Home: a fixed order of steps, each unlocking the next, with a count and a
// bar above. Done steps say what was set and still link to their page; the current step holds the
// page's only primary button; later steps are grey.
import React from "react";
import { cx } from "./cx";
import { setupProgress } from "./text";

export interface SetupStep {
  id: string;
  title: string;
  /** Done: what was set ("Acme Robotics · you are the owner"). Otherwise: what the step is for. */
  detail?: React.ReactNode;
  state: "done" | "current" | "todo";
  /** Where the step's page is; a done step's title links there. */
  href?: string;
  /** The current step's primary button, or Skip on an optional one. */
  action?: React.ReactNode;
}

export function SetupList({ steps, label = "Setup", testid }: { steps: SetupStep[]; label?: string; testid?: string }) {
  const p = setupProgress(steps.map((s) => s.state));
  return (
    <div className="flex min-w-0 flex-col gap-2.5 font-sans text-control text-fg" data-testid={testid}>
      <div className="flex items-center gap-3">
        <span className="flex-none text-s text-dim" data-testid={testid ? `${testid}-count` : undefined}>{p.words}</span>
        <div role="progressbar" aria-label={label} aria-valuemin={0} aria-valuemax={p.total} aria-valuenow={p.done} aria-valuetext={p.words}
          className="h-1 min-w-0 flex-1 overflow-hidden rounded-full bg-selection-strong">
          <span className="block h-full rounded-full bg-accent" style={{ width: `${p.share * 100}%` }} />
        </div>
      </div>
      <ol className="m-0 list-none rounded-l border border-line bg-surface-1 p-0">
        {steps.map((s, i) => (
          <li key={s.id} data-state={s.state} aria-current={s.state === "current" ? "step" : undefined}
            className={cx("flex items-start gap-3.5 px-4 py-3.5", i > 0 && "border-t border-line", s.state === "current" && "bg-surface-2",
              i === 0 && "rounded-t-l", i === steps.length - 1 && "rounded-b-l")}>
            <span aria-hidden="true" className={cx("mt-px grid size-[22px] flex-none place-items-center rounded-full text-xs font-semibold",
              s.state === "done" ? "border-2 border-green text-green" : s.state === "current" ? "border border-accent bg-accent text-on-tone" : "border border-line-2 text-dim")}>
              {s.state === "done"
                ? <svg width="10" height="10" viewBox="0 0 12 12"><path d="M2.5 6.5 5 9l4.5-6" fill="none" stroke="currentColor" strokeWidth="2" /></svg>
                : i + 1}
            </span>
            <div className="flex min-w-0 flex-1 flex-col">
              <span className={cx("font-semibold wrap-anywhere", s.state === "todo" && "text-dim")}>
                {s.href && s.state === "done" ? <a href={s.href} className="text-fg no-underline hover:underline hover:underline-offset-3">{s.title}</a> : s.title}
                <span className="sr-only">{s.state === "done" ? " (done)" : s.state === "current" ? " (next)" : ""}</span>
              </span>
              {s.detail && <span className="text-s text-dim wrap-anywhere">{s.detail}</span>}
            </div>
            {s.action && <div className="flex flex-none items-center gap-2">{s.action}</div>}
          </li>
        ))}
      </ol>
    </div>
  );
}
