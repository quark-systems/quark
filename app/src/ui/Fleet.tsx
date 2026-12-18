// Parts of the fleet view: a bar split by what uses a node's memory, a node's card, and the first
// cell of a tree row (org › runtime › worker host › worker) in a table.
import React from "react";
import { cx } from "./cx";
import { Icon } from "./Icon";
import { Meter } from "./Meter";
import { showFullTextWhenCut } from "./Fit";

/** Colours for up to six groups (orgs) in a StackBar, by index; they repeat after that. */
export const GROUP_FILL = ["var(--blue)", "var(--green)", "var(--violet)", "var(--yellow)", "var(--accent)", "var(--text-dim)"];

export interface StackSegment {
  /** Who or what: "Dana Okafor". Written in the segment when it fits, and in its tooltip. */
  label: string;
  /** Share of the whole, 0 to 100. */
  percent: number;
  /** Index into GROUP_FILL: segments of one org share a colour. */
  group: number;
  /** The full description for the tooltip: "Dana Okafor: runtime and 2 worker hosts, 41 GiB". */
  detail?: string;
}

/** A bar of what uses a whole, one segment each; grey is what is left. Pair it with a legend. */
export function StackBar({ segments, label, testid }: { segments: StackSegment[]; label: string; testid?: string }) {
  const used = segments.reduce((n, s) => n + s.percent, 0);
  return (
    <div role="img" aria-label={`${label}: ${segments.map((s) => `${s.label} ${Math.round(s.percent)}%`).join(", ")}; ${Math.max(0, Math.round(100 - used))}% free`}
      data-testid={testid} className="flex h-[22px] gap-px overflow-hidden rounded-s bg-surface-3">
      {segments.map((s, i) => (
        <span key={i} title={s.detail ?? s.label} style={{ width: `${s.percent}%`, background: GROUP_FILL[s.group % GROUP_FILL.length] }}
          className="grid min-w-0 place-items-center overflow-hidden px-1 text-[10px] font-semibold whitespace-nowrap text-on-tone">
          {s.percent >= 9 ? s.label : ""}
        </span>
      ))}
    </div>
  );
}

/** One node: its name, type and zone, state, memory by what runs on it, CPU and disk, and a note. */
export function NodeCard({ name, sub, state, segments, memory, cpu, disk, chips, note, warn, onOpen, testid }: {
  name: string;
  /** "r8g.4xlarge · us-west-2a". */
  sub?: string;
  /** A StatePill for its condition. */
  state: React.ReactNode;
  segments: StackSegment[];
  memory: number | null;
  cpu: number | null;
  disk: number | null;
  /** What runs here, as chips. */
  chips?: React.ReactNode;
  /** One line on what happens next: "The next wake that needs over 3 GiB goes to another node." */
  note?: React.ReactNode;
  /** Outline the card: the node is under pressure. */
  warn?: boolean;
  onOpen?: () => void;
  testid?: string;
}) {
  return (
    <section data-testid={testid} aria-label={name}
      className={cx("flex min-w-0 flex-col gap-2.5 rounded-l border bg-surface-1 px-3.5 py-3 font-sans text-control", warn ? "border-yellow" : "border-line")}>
      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
        {onOpen
          ? <button type="button" onClick={onOpen} className="cursor-pointer border-0 bg-transparent p-0 font-mono text-[13px] text-link hover:underline focus-visible:outline-2 focus-visible:outline-accent">{name}</button>
          : <span className="font-mono text-[13px] text-fg">{name}</span>}
        {sub && <span className="min-w-0 truncate text-s text-dim" onMouseEnter={showFullTextWhenCut}>{sub}</span>}
        <span className="ml-auto">{state}</span>
      </div>
      <div className="flex flex-col gap-1">
        <div className="flex items-center text-s text-dim"><span>Memory by what runs here</span>
          <span className="ml-auto tabular-nums">{memory === null ? "—" : `${Math.round(memory)}% used`}</span></div>
        <StackBar segments={segments} label={`Memory on ${name}`} />
      </div>
      <div className="grid grid-cols-2 gap-3">
        <div className="flex min-w-0 flex-col text-s text-dim">CPU<Meter percent={cpu} label={`CPU, ${name}`} compact /></div>
        <div className="flex min-w-0 flex-col text-s text-dim">Disk<Meter percent={disk} label={`Disk, ${name}`} compact /></div>
      </div>
      {chips && <div className="flex flex-wrap gap-1.5">{chips}</div>}
      {note && <div className="text-s text-fg">{note}</div>}
    </section>
  );
}

/** A chip for one thing on a node, with its group's colour. */
export function GroupChip({ group, children }: { group: number; children: React.ReactNode }) {
  return (
    <span className="inline-flex h-6 max-w-[240px] items-center gap-1.5 rounded-s bg-surface-3 px-2 text-s text-fg" onMouseEnter={showFullTextWhenCut}>
      <span aria-hidden="true" className="size-2 flex-none rounded-[2px]" style={{ background: GROUP_FILL[group % GROUP_FILL.length] }} />
      <span className="min-w-0 truncate">{children}</span>
    </span>
  );
}

/** The first cell of a tree row: indent by depth, a toggle when it has children, then name and a line under. */
export function TreeCell({ depth, expanded, onToggle, name, sub, strong }: {
  depth: number;
  /** undefined: no children (no toggle). */
  expanded?: boolean;
  onToggle?: () => void;
  name: React.ReactNode;
  sub?: React.ReactNode;
  /** Top-level rows (orgs) read heavier. */
  strong?: boolean;
}) {
  return (
    <div className="flex min-w-0 items-center gap-1.5" style={{ paddingLeft: depth * 22 }}>
      {expanded === undefined
        ? <span className="w-5 flex-none" />
        : <button type="button" onClick={onToggle} aria-expanded={expanded} aria-label={expanded ? "Collapse" : "Expand"}
            className="grid size-5 flex-none cursor-pointer place-items-center rounded-s border-0 bg-transparent p-0 text-faint hover:bg-selection hover:text-fg focus-visible:outline-2 focus-visible:outline-accent">
            <Icon name={expanded ? "chevron-down" : "chevron-right"} size={12} />
          </button>}
      <span className="flex min-w-0 flex-col">
        <span className={cx("truncate text-fg", strong ? "font-semibold" : "font-medium")} onMouseEnter={showFullTextWhenCut}>{name}</span>
        {sub && <span className="truncate text-s text-faint" onMouseEnter={showFullTextWhenCut}>{sub}</span>}
      </span>
    </div>
  );
}
