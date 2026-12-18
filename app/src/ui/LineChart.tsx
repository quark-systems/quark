// Percent over time for a few series (CPU, memory, disk), with a dashed line where the alarm sits.
// The legend names each series; the chart's label says what changed, for screen readers.
import React from "react";

export interface ChartSeries { label: string; color: string; points: (number | null)[] }

export function LineChart({ series, label, threshold, from, to, height = 120, testid }: {
  series: ChartSeries[];
  /** What the chart shows and what changed: "Memory climbed from 62% to 84% over 24 hours". */
  label: string;
  /** Percent where the alarm sits; drawn dashed. */
  threshold?: number;
  /** Labels under the left and right ends: "05:00 yesterday", "now". */
  from?: string;
  to?: string;
  height?: number;
  testid?: string;
}) {
  const n = Math.max(2, ...series.map((s) => s.points.length));
  const x = (i: number) => (i / (n - 1)) * 640;
  const y = (v: number) => 100 - Math.max(0, Math.min(100, v));
  const path = (pts: (number | null)[]) => {
    let d = "", pen = false;
    pts.forEach((v, i) => {
      if (v === null || !isFinite(v)) { pen = false; return; }
      d += `${pen ? "L" : "M"}${x(i).toFixed(1)},${y(v).toFixed(1)}`;
      pen = true;
    });
    return d;
  };
  return (
    <figure className="m-0 flex flex-col gap-2 font-sans" data-testid={testid}>
      <div className="flex flex-wrap gap-x-3.5 gap-y-1 text-s text-dim">
        {series.map((s) => <span key={s.label} className="inline-flex items-center gap-1.5"><i aria-hidden="true" className="inline-block h-[3px] w-2.5 rounded-sm" style={{ background: s.color }} />{s.label}</span>)}
        {threshold !== undefined && <span className="ml-auto">Dashed line: {threshold}% alarm</span>}
      </div>
      <svg viewBox="0 0 640 100" preserveAspectRatio="none" width="100%" height={height} role="img" aria-label={label}
        className="block border-b border-l border-line">
        {threshold !== undefined && <line x1="0" x2="640" y1={y(threshold)} y2={y(threshold)} stroke="var(--yellow)" strokeWidth="1" strokeDasharray="4 4" vectorEffect="non-scaling-stroke" />}
        {series.map((s) => <path key={s.label} d={path(s.points)} fill="none" stroke={s.color} strokeWidth="2" vectorEffect="non-scaling-stroke" strokeLinejoin="round" />)}
      </svg>
      {(from || to) && <figcaption className="flex justify-between text-s text-faint"><span>{from}</span><span>{to}</span></figcaption>}
    </figure>
  );
}
