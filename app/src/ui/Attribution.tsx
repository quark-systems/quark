// Who is accountable for work and what started it, from the first-start snapshots
// (see `attribution.ts` for the wording). One shared part for the task view, Project
// settings and, later, agents: same labels, same proof wording everywhere.
//
// `quiet` (the task view): render nothing when `accountable` is absent, not known,
// declared or only declared, unless `started_by` holds a person confirmed by a
// sign-in, so a Quark used alone adds no line to every task. `inline` renders the
// one line above the tabs: the proof sits straight after the name, the name cuts
// first, and the full wording (why, and that the same person started it) is on
// hover even when nothing is cut. Without `quiet` (Project settings) always show:
// when everything is not known, one "Not known" line is enough.
import React from "react";
import type { Accountable, StartedBy } from "../api/attribution";
import { attributionLines, taskViewShows, type AttributionSubject } from "../attribution";
import { Fit } from "./Fit";
import { cx } from "./cx";

const fullText = (lines: ReturnType<typeof attributionLines>) =>
  lines.map((l) => `${l.label}: ${l.name ? `${l.name} · ` : ""}${l.detail}`).join(" · ");

export function Attribution({ startedBy, accountable, quiet = false, subject = "task", inline = false, className, testid = "attribution" }: {
  startedBy?: StartedBy | null;
  accountable?: Accountable | null;
  quiet?: boolean;
  subject?: AttributionSubject;
  /** One line above the tabs on a task view. */
  inline?: boolean;
  className?: string;
  testid?: string;
}) {
  if (quiet && !taskViewShows(startedBy, accountable)) return null;
  const lines = attributionLines(startedBy, accountable, subject);
  if (!quiet && (!lines.length || lines.every((l) => !l.name && l.detail === "Not known"))) {
    return <p className={cx("m-0 font-sans text-s text-dim", className)} data-testid={testid}>Not known</p>;
  }
  if (inline) {
    const full = fullText(lines);
    const visible = lines.map((l) => `${l.label}: ${l.name ? `${l.name} · ` : ""}${l.short}`).join(" · ");
    const segments: React.ReactNode[] = [];
    lines.forEach((l, i) => {
      if (i) segments.push(" ", <span key={`sep-${i}`} className="shrink-0 text-dim">·</span>, " ");
      segments.push(<span key={`${l.label}-label`} className="shrink-0 text-dim">{l.label}:</span>, " ");
      // One line: the name takes only the width it needs (no grow), shrinks
      // first with a small minimum, then the detail cuts.
      // The name shrinks first, down to its minimum, before the detail loses
      // anything: a shrink factor orders the loss, it does not share it.
      if (l.name) segments.push(<Fit key={`${l.label}-name`} style={{ flexShrink: 1000 }} className="shrink min-w-12 font-medium text-fg">{l.name}</Fit>, " ", <span key={`${l.label}-name-sep`} className="shrink-0 text-dim">·</span>, " ");
      segments.push(<Fit key={`${l.label}-detail`} style={{ flexShrink: 1 }} className="shrink min-w-0 text-dim">{l.short}</Fit>);
    });
    return (
      <p className={cx("m-0 flex min-w-0 items-baseline gap-1.5 font-sans text-s", className)} data-testid={testid}
        title={full !== visible ? full : undefined}>
        {segments}
      </p>
    );
  }
  return (
    <dl className={cx("m-0 flex flex-col gap-1 font-sans text-s", className)} data-testid={testid}>
      {lines.map((l) => (
        <div key={l.label} className="flex min-w-0 items-baseline gap-2">
          <dt className="shrink-0 text-dim">{l.label}</dt>
          {/* The name keeps its full width; the explanation flows on
              behind it as text, wrapping onto the next line when the
              line fills. The dot travels with the explanation, so it
              never stands alone at the end of a line. Only a name
              longer than the whole line is cut (Fit, full text on hover). */}
          <dd className="m-0 min-w-0 flex flex-wrap items-baseline gap-x-1.5 gap-y-0.5">
            {l.name && <Fit className="max-w-full shrink-0 font-medium text-fg">{l.name}</Fit>}
            <span className="min-w-0 flex-1 break-words text-dim">{l.name ? `· ${l.detail}` : l.detail}</span>
          </dd>
        </div>
      ))}
    </dl>
  );
}
