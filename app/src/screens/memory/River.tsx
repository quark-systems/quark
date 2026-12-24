// The River: what each stretch of time taught the project, by topic. A band is a topic, as thick as
// the memories it gained; archived ones count too, since they were learned then.
import React, { useMemo } from "react";
import type { ArchivedMemory, BeadsMemory } from "../../api";
import { river } from "../../memory";
import { EmptyState } from "../../ui";
import { useSize } from "./Atlas";
import { topicColor, TopicMark } from "./topics";

const SIDE = 24, TOP = 26, FOOT = 30;
const day = (iso: string) => new Date(iso + "T12:00:00").toLocaleDateString(undefined, { month: "short", day: "numeric" });

/** A path through the points that is level at each, so a band never swells past its count. */
function curve(points: [number, number][]): string {
  return points.map(([x, y], i) => {
    if (!i) return `${x},${y}`;
    const [px, py] = points[i - 1], mid = (px + x) / 2;
    return `C${mid},${py} ${mid},${y} ${x},${y}`;
  }).join("");
}

export function River({ memories, archive, topics }: { memories: BeadsMemory[]; archive: ArchivedMemory[]; topics: string[] }) {
  const data = useMemo(() => river(memories, archive), [memories, archive]);
  const [box, { w, h }] = useSize();
  if (!data) return <EmptyState title="Not enough to draw yet">The river needs memories from at least two days.</EmptyState>;
  const { steps, stepDays, bands, totals } = data;
  const most = Math.max(...totals), peak = totals.indexOf(most);
  const X = (i: number) => SIDE + (i * (w - 2 * SIDE)) / (steps.length - 1);
  // Lightly smoothed, so a quiet day narrows a band instead of cutting it.
  const smooth = bands.map(({ counts }) => counts.map((n, i) => 0.25 * (counts[i - 1] ?? n) + 0.5 * n + 0.25 * (counts[i + 1] ?? n)));
  const sums = steps.map((_, i) => smooth.reduce((a, b) => a + b[i], 0));
  const scale = (h - TOP - FOOT) / Math.max(...sums), middle = TOP + (h - TOP - FOOT) / 2;
  let edge = sums.map((s) => middle - (s * scale) / 2);
  const shapes = smooth.map((band, k) => {
    const next = edge.map((y, i) => y + band[i] * scale);
    const d = `M${curve(edge.map((y, i) => [X(i), y]))}L${curve(next.map((y, i) => [X(i), y] as [number, number]).reverse())}Z`;
    edge = next;
    return { topic: bands[k].topic, total: bands[k].counts.reduce((a, b) => a + b, 0), d };
  });
  const every = Math.max(1, Math.ceil(steps.length / Math.max(2, Math.floor(w / 110))));
  const total = totals.reduce((a, b) => a + b, 0);
  return (
    <div className="mem-river" data-testid="memory-river">
      <p className="small-text">{total} memories since {day(steps[0])}, {archive.length} of them archived. The most in a {stepDays === 1 ? "day" : "week"} was {most}, {stepDays === 1 ? "on" : "from"} {day(steps[peak])}.</p>
      <div className="mem-river-chart" ref={box}>
        {w > 0 && h > 0 && (
          <svg width={w} height={h} role="img" aria-label={`Memories learned over time: ${shapes.map((s) => `${s.topic ?? "no topic"} ${s.total}`).join(", ")}`}>
            {shapes.map((s) => (
              <path key={s.topic ?? ""} d={s.d} fill={topicColor(topics, s.topic)} fillOpacity={0.8} stroke="var(--bg)" strokeWidth={1}>
                <title>{`${s.topic ?? "No topic yet"}: ${s.total}`}</title>
              </path>
            ))}
            {steps.map((s, i) => i % every === 0 && (
              <text key={s} x={X(i)} y={h - 8} textAnchor={i === 0 ? "start" : i === steps.length - 1 ? "end" : "middle"} className="mem-axis">{day(s)}</text>
            ))}
          </svg>
        )}
      </div>
      <div className="mem-atlas-key small-text">{shapes.map((s) => <TopicMark key={s.topic ?? ""} topics={topics} topic={s.topic} />)}</div>
    </div>
  );
}
