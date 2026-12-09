// An activity log: moments in time order on a rail of dots, with each worker in its own lane that
// branches off where it started and rejoins where it finished. A running moment pulses, a failed
// one says Failed, and a moment that waits on a person can hold its card (a decision, a memory) so
// it is answered in place. The log follows new moments unless you have scrolled up to read.
// Design ideas from affectUI's agent activity log; no code from it.
import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { cx } from "./cx";
import type { RailRow } from "./activityRail";

export type ActivityDot = "running" | "needs-you" | "ok" | "failed" | "person" | "info";

export interface ActivityLogItem {
  key: string;
  /** RFC 3339. */
  at: string;
  dot: ActivityDot;
  /** Who: a mark and a name. */
  who: React.ReactNode;
  /** A short word for the kind of moment: edit, decision, PR. */
  kind?: string;
  /** A word beside the kind, such as Failed or Running; never carried by colour alone. */
  badge?: { label: string; tone: "failed" | "busy" | "needs-you" | "ready" };
  text: React.ReactNode;
  /** Longer text, folded behind "More". */
  detail?: React.ReactNode;
  /** Chips: files, workers, PRs, issues. */
  chips?: React.ReactNode;
  /** A card answered in place. */
  card?: React.ReactNode;
  /** A short group label shown above this moment, such as a day. */
  group?: string;
  rail?: RailRow;
}

const LANE = 10;
const DOT = 9;
const DOT_TOP = 9;

function formatTime(at: string): string {
  const d = new Date(at);
  return Number.isNaN(d.getTime()) ? "" : d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}

const BADGE: Record<NonNullable<ActivityLogItem["badge"]>["tone"], string> = {
  failed: "border-red/40 text-danger-fg",
  busy: "border-blue/40 text-blue",
  "needs-you": "border-violet/40 text-violet",
  ready: "border-green/40 text-green",
};

function Rail({ row, lanes, dot }: { row: RailRow; lanes: number; dot: ActivityDot }) {
  const x = (l: number) => 6 + l * LANE;
  const mid = DOT_TOP + DOT / 2;
  return (
    <div className="relative flex-none" style={{ width: 12 + (lanes - 1) * LANE + 8 }} aria-hidden="true">
      {row.segs.map((s, i) => (
        <span key={i} className={cx("absolute w-px", s.lane === 0 ? "bg-line-2" : "bg-violet/40")}
          style={{ left: x(s.lane), top: s.from === "top" ? 0 : mid, ...(s.to === "bottom" ? { bottom: 0 } : { height: s.from === "top" ? mid : 0 }) }} />
      ))}
      {row.link && (
        <span className="absolute h-px bg-violet/40" style={{ left: x(0), top: mid, width: x(row.link.lane) - x(0) }} />
      )}
      <span className={cx("activity-dot absolute rounded-full border-2 box-border", `is-${dot}`)}
        style={{ left: x(row.lane) - (DOT - 1) / 2, top: DOT_TOP, width: DOT, height: DOT }} />
    </div>
  );
}

function Moment({ item, lanes }: { item: ActivityLogItem; lanes: number }) {
  const [open, setOpen] = useState(false);
  const row = item.rail ?? { lane: 0, segs: [{ lane: 0, from: "top", to: "bottom" }] };
  return (
    <li className={cx("activity-moment flex gap-2 pr-3 pl-2", item.dot === "running" && "is-running")} data-testid="activity-moment" data-dot={item.dot}>
      <time dateTime={item.at} title={item.at} className="w-[52px] flex-none pt-[5px] text-right text-xs tabular-nums text-faint">{formatTime(item.at)}</time>
      <Rail row={row} lanes={lanes} dot={item.dot} />
      <div className="flex min-w-0 flex-1 flex-col gap-1 pt-0.5 pb-3">
        <div className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs text-dim">
          {item.who}
          {item.kind && <span className="font-mono text-[11px] text-faint">{item.kind}</span>}
          {item.badge && <span className={cx("rounded-full border px-1.5 text-[11px]", BADGE[item.badge.tone])}>{item.badge.label}</span>}
        </div>
        <div className="min-w-0 text-m leading-snug text-fg [overflow-wrap:anywhere]">{item.text}</div>
        {item.detail && (open
          ? <div className="min-w-0 text-s text-dim">{item.detail}<button type="button" className="activity-more" onClick={() => setOpen(false)}>Less</button></div>
          : <button type="button" className="activity-more self-start" onClick={() => setOpen(true)} aria-expanded={false}>More</button>)}
        {item.chips && <div className="flex flex-wrap gap-1.5">{item.chips}</div>}
        {item.card && <div className="mt-1 min-w-0">{item.card}</div>}
      </div>
    </li>
  );
}

/** A chip naming a file, worker, PR or issue; a link when it has somewhere to go. */
export function ActivityChip({ href, children, title }: { href?: string; children: React.ReactNode; title?: string }) {
  const cls = "inline-flex h-[22px] max-w-full min-w-0 items-center gap-1 truncate rounded-s border border-line-2 bg-surface-2 px-2 font-mono text-[11px] text-fg no-underline";
  return href
    ? <a className={cx(cls, "hover:border-accent hover:text-link")} href={href} title={title}>{children}</a>
    : <span className={cls} title={title}>{children}</span>;
}

export function ActivityLog({ items, lanes = 1, empty = "Nothing happened yet.", before, label = "Activity", className, follow = true }: {
  /** Oldest first. */
  items: ActivityLogItem[];
  /** How many lanes the rail uses (`railFor`). */
  lanes?: number;
  empty?: React.ReactNode;
  /** Shown above the oldest moment, e.g. a "Show earlier" button. */
  before?: React.ReactNode;
  label?: string;
  className?: string;
  /** Scroll to new moments unless the reader has scrolled up. */
  follow?: boolean;
}) {
  const box = useRef<HTMLDivElement>(null);
  const atEnd = useRef(true);
  const last = items[items.length - 1]?.key;
  useLayoutEffect(() => {
    const el = box.current;
    if (el && follow && atEnd.current) el.scrollTop = el.scrollHeight;
  }, [last, follow]);
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const onScroll = () => { atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40; };
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, []);
  return (
    <div ref={box} className={cx("activity-log min-h-0 overflow-y-auto", className)} tabIndex={0} aria-label={label} data-testid="activity-log">
      {before}
      {items.length === 0 ? <p className="px-4 py-6 text-s text-dim">{empty}</p> : (
        <ol className="m-0 list-none p-0 py-2">
          {items.map((item) => (
            <React.Fragment key={item.key}>
              {item.group && <li className="ui-section-label px-4 pt-2 pb-1" aria-hidden="true"><span>{item.group}</span></li>}
              <Moment item={item} lanes={lanes} />
            </React.Fragment>
          ))}
        </ol>
      )}
    </div>
  );
}
