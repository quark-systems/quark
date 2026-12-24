// Parts of a runtime's live map: a column for each machine its agents run on, a chip for each agent
// in it, coloured by project, and the lines from a project's coordinator to its workers. The sizes
// are fixed, so the lines are worked out from a chip's column and row and never measured.
import React from "react";
import { cx } from "./cx";
import { GROUP_FILL } from "./Fleet";
import { Meter } from "./Meter";
import { StatusDot } from "./index";
import { showFullTextWhenCut } from "./Fit";
import type { Tone } from "./tone";

const COLUMN = 200, GAP = 16, HEAD = 200, CHIP = 46, STEP = 54, PAD = 8;

/** How wide `columns` HostColumns are, side by side. */
export function mapWidth(columns: number): number { return Math.max(0, columns * (COLUMN + GAP) - GAP); }

/** How tall every column is when the longest holds `rows` chips. */
export function mapHeight(rows: number): number { return HEAD + Math.max(3, rows) * STEP + 44; }

/** One machine as a column: its name, state, CPU and memory, then its chips, then a line at the foot. */
export function HostColumn({ index, rows, name, state, meta, cpu, memory, heading, foot, look = "awake", selected, onOpen, children, testid }: {
  /** Its place from the left, and the longest column's chip count: they set where it is and how tall. */
  index: number; rows: number;
  name: string;
  /** A StatePill for its condition. */
  state: React.ReactNode;
  /** One line under the state: "24 GiB · node-a1". */
  meta?: string;
  /** Percents; null when not known. */
  cpu: number | null; memory: number | null;
  /** What the chips are: "Coordinators", "Workers", "Last ran". */
  heading: string;
  foot: React.ReactNode;
  /** `asleep` is dashed and flat, `trouble` outlined. */
  look?: "awake" | "asleep" | "trouble";
  selected?: boolean;
  /** Opens its drawer, from its name. */
  onOpen?: () => void;
  /** WorkerChips. */
  children?: React.ReactNode;
  testid?: string;
}) {
  return (
    <section aria-label={name} data-testid={testid} style={{ left: index * (COLUMN + GAP), width: COLUMN, height: mapHeight(rows) }}
      className={cx("absolute top-0 box-border flex flex-col rounded-l border font-sans text-control",
        look === "asleep" ? "border-dashed border-line-2 bg-transparent" : look === "trouble" ? "border-yellow bg-surface-1" : "border-line bg-surface-1",
        selected && "outline-2 outline-accent")}>
      <div className="flex min-w-0 flex-col gap-1 px-2.5 pt-2.5">
        {onOpen
          ? <button type="button" onClick={onOpen} onMouseEnter={showFullTextWhenCut} className="z-10 max-w-full cursor-pointer truncate border-0 bg-transparent p-0 text-left font-mono text-[13px] text-link hover:underline focus-visible:outline-2 focus-visible:outline-accent">{name}</button>
          : <span className="truncate font-semibold text-fg" onMouseEnter={showFullTextWhenCut}>{name}</span>}
        <span className="flex min-w-0">{state}</span>
        <span className="min-h-[18px] truncate text-s text-faint" onMouseEnter={showFullTextWhenCut}>{meta}</span>
        <div className="mt-1 flex flex-col text-s text-dim">CPU<Meter percent={cpu} label={`CPU, ${name}`} compact />Memory<Meter percent={memory} label={`Memory, ${name}`} compact /></div>
      </div>
      <span className="absolute left-2.5 text-xs font-semibold tracking-[0.04em] text-faint uppercase" style={{ top: HEAD - 22 }}>{heading}</span>
      <ul className="m-0 list-none p-0">{children}</ul>
      <div className="mt-auto truncate border-t border-line px-2.5 py-2 text-s text-dim" onMouseEnter={showFullTextWhenCut}>{foot}</div>
    </section>
  );
}

/** One agent in a HostColumn: its name with its project's colour, then its state and harness. */
export function WorkerChip({ row, name, group, tone, detail, asks, faded }: {
  /** Its place in the column, from 0. */
  row: number;
  name: string;
  /** Index into GROUP_FILL: a project keeps one colour on the whole map. */
  group: number;
  tone: Tone;
  /** "Codex · needs you": the state is always in words too. */
  detail: string;
  /** Waits for a person: tinted. */
  asks?: boolean;
  /** Isn't running now, on a machine that sleeps or is down. */
  faded?: boolean;
}) {
  return (
    <li data-testid="worker-chip" style={{ top: HEAD + row * STEP, left: PAD, right: PAD, height: CHIP }}
      className={cx("absolute z-10 box-border flex flex-col justify-center gap-0.5 rounded-m border px-2",
        asks ? "border-violet/50 bg-[color-mix(in_srgb,var(--violet)_12%,var(--color-surface-1))]" : faded ? "border-dashed border-line-2 bg-surface-1" : "border-line-2 bg-surface-2")}>
      <span className="flex min-w-0 items-center gap-1.5">
        <span aria-hidden="true" className="size-2 flex-none rounded-[2px]" style={{ background: GROUP_FILL[group % GROUP_FILL.length] }} />
        <span className="min-w-0 truncate text-s text-fg" onMouseEnter={showFullTextWhenCut}>{name}</span>
      </span>
      <span className="flex min-w-0 items-center gap-1.5 text-s text-dim"><StatusDot tone={tone} /><span className="min-w-0 truncate" onMouseEnter={showFullTextWhenCut}>{detail}</span></span>
    </li>
  );
}

export interface MapLink {
  /** Column and row of each end; `from` is left of `to`. */
  from: [column: number, row: number]; to: [column: number, row: number];
  group: number;
  /** The worker isn't running: its machine is down or on its way. */
  dashed?: boolean;
}

/** The lines of the map, over the columns and under the chips. Decorative: every chip names its project by colour and in the tree. */
export function MapLinks({ links, columns, rows }: { links: MapLink[]; columns: number; rows: number }) {
  const y = (row: number) => HEAD + row * STEP + CHIP / 2;
  return (
    <svg aria-hidden="true" data-testid="map-links" width={mapWidth(columns)} height={mapHeight(rows)} className="pointer-events-none absolute top-0 left-0">
      {links.map((l, i) => {
        const x1 = l.from[0] * (COLUMN + GAP) + COLUMN - PAD, x2 = l.to[0] * (COLUMN + GAP) + PAD, m = (x1 + x2) / 2;
        const y1 = y(l.from[1]), y2 = y(l.to[1]);
        return <path key={i} d={`M${x1} ${y1} C${m} ${y1} ${m} ${y2} ${x2} ${y2}`} fill="none" strokeWidth={1.5}
          stroke={GROUP_FILL[l.group % GROUP_FILL.length]} strokeDasharray={l.dashed ? "4 3" : undefined} />;
      })}
    </svg>
  );
}
