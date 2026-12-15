// The few layout pieces every rebuilt console page shares: the page's head (its name, its one job
// in a line, and its one primary button), a section heading, and the classes of a table.
import React from "react";
import { cx } from "../ui";

export function PageHead({ title, sub, action }: { title: string; sub: string; action?: React.ReactNode }) {
  return (
    <header className="flex flex-wrap items-center gap-x-4 gap-y-2">
      <div className="flex min-w-0 flex-1 flex-col">
        <h1 className="m-0 text-[20px] leading-[1.3] font-semibold wrap-anywhere">{title}</h1>
        <p className="m-0 text-dim">{sub}</p>
      </div>
      {action}
    </header>
  );
}

export function SectionHead({ id, children, count, note, right }: { id?: string; children: React.ReactNode; count?: number; note?: string; right?: React.ReactNode }) {
  return (
    <div className="flex flex-wrap items-baseline gap-x-2.5 gap-y-1">
      <h2 id={id} className="m-0 text-[15px] leading-[1.4] font-semibold">{children}</h2>
      {count !== undefined && <span className="text-s text-dim tabular-nums">{count}</span>}
      {note && <span className="text-s text-dim">{note}</span>}
      {right && <span className="ml-auto text-s">{right}</span>}
    </div>
  );
}

/** A table in a bordered box. Columns size themselves; the first one takes what is left and truncates. */
export function Table({ label, head, children, empty, testid }: {
  /** Names the table for screen readers: "Projects in Acme Robotics". */
  label: string;
  head: { label: string; className?: string; hidden?: boolean }[];
  children: React.ReactNode;
  /** Shown under the head when there are no rows. */
  empty?: React.ReactNode;
  testid?: string;
}) {
  return (
    <div className="overflow-x-auto rounded-l border border-line bg-surface-1">
      <table aria-label={label} data-testid={testid} className="w-full border-collapse font-sans text-control text-fg">
        <thead>
          <tr>{head.map((h, i) => (
            <th key={i} scope="col" className={cx("h-9 px-3 text-left text-xs font-semibold tracking-[0.04em] whitespace-nowrap text-faint uppercase first:pl-4 last:pr-4", h.className)}>
              {h.hidden ? <span className="sr-only">{h.label}</span> : h.label}
            </th>
          ))}</tr>
        </thead>
        <tbody>{children}</tbody>
      </table>
      {empty}
    </div>
  );
}

/** A body cell: 52px rows with a line above. `grow` marks the column that takes the spare width and truncates. */
export function Td({ children, grow, right, className, ...rest }: React.TdHTMLAttributes<HTMLTableCellElement> & { grow?: boolean; right?: boolean }) {
  return <td {...rest} className={cx("h-[52px] border-t border-line px-3 py-1.5 align-middle first:pl-4 last:pr-4", grow ? "w-full max-w-0" : "whitespace-nowrap", right && "text-right", className)}>{children}</td>;
}

/** "Just now", "12 min ago", "Today, 9:40 AM", "Dec 11". */
export function lastActive(ts: string | null | undefined, now = Date.now()): string {
  const t = ts ? Date.parse(ts) : NaN;
  if (!isFinite(t)) return "—";
  const m = Math.round((now - t) / 60_000);
  if (m < 1) return "Just now";
  if (m < 60) return `${m} min ago`;
  const d = new Date(t), n = new Date(now);
  const time = d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  if (d.toDateString() === n.toDateString()) return `Today, ${time}`;
  return d.toLocaleDateString(undefined, d.getFullYear() === n.getFullYear() ? { month: "short", day: "numeric" } : { month: "short", day: "numeric", year: "numeric" });
}
