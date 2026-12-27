// The Atlas: every memory in force as a dot, those that say similar things near each other. Colour is
// the topic, size how often agents read it, a paler fill one that has faded. A dashed ring marks a
// snapshot, a violet one a memory the curator has a proposal about.
import React, { useEffect, useMemo, useState } from "react";
import { api, BeadsMemory, CurationItem, MemoryMap } from "../../api";
import { KIND_LABEL } from "../../memory";
import { errText } from "../../util";
import { EmptyState, FilterChip, TextInput } from "../../ui";
import { topicColor, TopicMark } from "./topics";

type Show = "all" | "rule" | "snapshot" | "faded" | "curator";
/** Below this strength a memory counts as faded. */
const FADED = 0.3;
const PAD = 34;

/** An element's size, kept up to date. */
export function useSize(): [(el: HTMLElement | null) => void, { w: number; h: number }] {
  const [el, setEl] = useState<HTMLElement | null>(null);
  const [size, setSize] = useState({ w: 0, h: 0 });
  useEffect(() => {
    if (!el) return;
    const watch = new ResizeObserver(([e]) => setSize({ w: Math.floor(e.contentRect.width), h: Math.floor(e.contentRect.height) }));
    watch.observe(el);
    return () => watch.disconnect();
  }, [el]);
  return [setEl, size];
}

export function Atlas({ pid, memories, topics, proposals, selected, onSelect, detail }: {
  pid: string; memories: BeadsMemory[]; topics: string[];
  /** What the curator proposes and nobody has decided. */
  proposals: CurationItem[];
  selected?: string; onSelect: (key: string) => void; detail: React.ReactNode;
}) {
  const [map, setMap] = useState<MemoryMap | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    api.memoryMap(pid).then((m) => { if (live) { setMap(m); setErr(null); } }).catch((e) => { if (live) setErr(errText(e)); });
    return () => { live = false; };
  }, [pid, memories]);

  const [query, setQuery] = useState("");
  const [show, setShow] = useState<Show>("all");
  const [box, { w, h }] = useSize();
  const byKey = useMemo(() => new Map(memories.map((m) => [m.key, m])), [memories]);
  const flagged = useMemo(() => new Set(proposals.flatMap((p) => p.keys)), [proposals]);
  const is: Record<Show, (m: BeadsMemory) => boolean> = {
    all: () => true,
    rule: (m) => m.details?.kind === "rule",
    snapshot: (m) => m.details?.kind === "snapshot",
    faded: (m) => (m.details?.strength ?? 1) < FADED,
    curator: (m) => flagged.has(m.key),
  };
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const matches = (m: BeadsMemory) => is[show](m) && words.every((q) => `${m.key} ${m.value}`.toLowerCase().includes(q));
  const shown = memories.filter(matches).length;
  const count = (s: Show) => memories.filter(is[s]).length;

  const X = (x: number) => PAD + x * Math.max(0, w - 2 * PAD), Y = (y: number) => PAD + y * Math.max(0, h - 2 * PAD);
  const at = new Map((map?.points ?? []).map((p) => [p.key, p]));
  const replaces = proposals.filter((p) => p.keep && (p.action === "supersede" || p.action === "merge")).flatMap((p) => p.keys.map((k) => [k, p.keep!] as const));
  /** The top of a topic's dots: its name goes above them. */
  const top = (topic: string) => Math.min(...(map?.points ?? []).filter((p) => byKey.get(p.key)?.details?.topic === topic).map((p) => p.y));
  const radius = (m: BeadsMemory) => 4 + Math.min(8, Math.sqrt(m.details?.reads ?? 0) * 1.6);

  return (
    <div className="mem-atlas" data-testid="memory-atlas">
      <div className="mem-atlas-tools">
        <TextInput aria-label="Search the atlas" placeholder="Search" value={query} onChange={(e) => setQuery(e.target.value)} className="mem-search" />
        <FilterChip label="All" count={memories.length} selected={show === "all"} onClick={() => setShow("all")} />
        <FilterChip label="Rules" count={count("rule")} selected={show === "rule"} onClick={() => setShow("rule")} />
        <FilterChip label="Snapshots" count={count("snapshot")} selected={show === "snapshot"} onClick={() => setShow("snapshot")} />
        <FilterChip label="Faded" count={count("faded")} selected={show === "faded"} onClick={() => setShow("faded")} />
        {flagged.size > 0 && <FilterChip label="Curator's" count={count("curator")} selected={show === "curator"} onClick={() => setShow("curator")} />}
        <span className="faint small-text" role="status">{shown === memories.length ? "" : `${shown} shown`}</span>
      </div>
      <div className="mem-atlas-sky" ref={box}>
        {err && <EmptyState title="The atlas could not be drawn">{err}</EmptyState>}
        {!err && map && !map.points.length && <EmptyState title="Nothing kept yet">Memories appear here once this project keeps some.</EmptyState>}
        {w > 0 && map && (
          <svg width={w} height={h} role="group" aria-label="Memories by what they say">
            <defs><marker id="mem-arrow" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="7" markerHeight="7" orient="auto"><path d="M0,0 L8,4 L0,8 z" fill="var(--violet)" /></marker></defs>
            {replaces.map(([from, to]) => {
              const a = at.get(from), b = at.get(to);
              return a && b && <line key={`${from}>${to}`} x1={X(a.x)} y1={Y(a.y)} x2={X(b.x)} y2={Y(b.y)} stroke="var(--violet)" strokeWidth={1.4} strokeDasharray="4 3" markerEnd="url(#mem-arrow)" />;
            })}
            {map.points.map((p) => {
              const m = byKey.get(p.key);
              if (!m) return null;
              const x = X(p.x), y = Y(p.y), r = radius(m), on = matches(m), color = topicColor(topics, m.details?.topic);
              return (
                <g key={p.key} role="button" tabIndex={on ? 0 : -1} aria-pressed={p.key === selected} aria-label={`${m.key}: ${m.value.slice(0, 120)}`} data-testid="atlas-dot"
                  className="mem-dot" opacity={on ? 1 : 0.12} onClick={() => onSelect(p.key)}
                  onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onSelect(p.key); } }}>
                  <title>{`${m.key}\n${m.value.slice(0, 200)}`}</title>
                  {p.key === selected && <circle cx={x} cy={y} r={r + 6} fill="none" stroke="var(--fg)" strokeWidth={1.5} />}
                  {flagged.has(p.key) ? <circle cx={x} cy={y} r={r + 3} fill="none" stroke="var(--violet)" strokeWidth={1.5} />
                    : m.details?.kind === "snapshot" && <circle cx={x} cy={y} r={r + 3} fill="none" stroke="var(--fg-dim)" strokeDasharray="2 2" />}
                  <circle cx={x} cy={y} r={r} fill={color} fillOpacity={0.25 + 0.75 * (m.details?.strength ?? 1)} stroke={color} />
                </g>
              );
            })}
          </svg>
        )}
        {/* After the dots, so a name is never under one; its outline keeps it readable over one. */}
        {w > 0 && map?.topics.map((t) => {
          const x = Math.min(w - 70, Math.max(70, X(t.x)));
          return (
            <span key={t.topic} className="mem-topic" title={t.topic} data-testid="atlas-topic"
              style={{ left: x, top: Math.max(2, Y(Math.min(t.y, top(t.topic))) - 30), maxWidth: Math.min(220, 2 * Math.min(x, w - x) - 8) }}>{t.topic}</span>
          );
        })}
      </div>
      <aside className="mem-atlas-detail">{detail ?? <div className="empty">Select a memory.</div>}</aside>
      <div className="mem-atlas-key faint small-text">
        {topics.slice(0, 12).map((t) => <TopicMark key={t} topics={topics} topic={t} />)}
        <span>Bigger is read more, paler has faded, dashed is a {KIND_LABEL.snapshot.toLowerCase()}{flagged.size > 0 && ", a violet ring has a proposal"}.</span>
      </div>
    </div>
  );
}
