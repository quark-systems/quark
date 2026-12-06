// A compaction's summary, split into the sections the harness wrote, for the compaction card.
// Harnesses write summaries differently: Kiro, Bob and Codex use Markdown headings (Overview,
// Goal, Decisions…), Claude Code numbered lines ("1. Primary Request and Intent:"), others
// plain prose. Whatever the shape, the reader gets one tab per section.
import type { CompactionInfo, TranscriptItem } from "../../api";

export interface SummarySection {
  /** The heading as the harness wrote it. */
  title: string;
  /** A short tab label: the heading before any " - " or ":" subtitle. */
  label: string;
  /** The section's Markdown, without its heading. */
  body: string;
}

const FENCE = /^\s*(```|~~~)/;

/** The summary's lines that are not inside a code fence, by index. */
function outsideFences(lines: string[]): boolean[] {
  let inFence = false;
  return lines.map((l) => {
    if (FENCE.test(l)) { inFence = !inFence; return false; }
    return !inFence;
  });
}

function label(title: string): string {
  const short = title.split(/\s+[-–—]\s+|:\s/)[0].trim();
  return short || title;
}

/** Splits at the lines `heading` matches (returning the title), when at least two do. */
function splitAt(lines: string[], open: boolean[], heading: (line: string) => string | null): SummarySection[] | null {
  const at: { i: number; title: string }[] = [];
  lines.forEach((l, i) => {
    const t = open[i] ? heading(l) : null;
    if (t) at.push({ i, title: t });
  });
  if (at.length < 2) return null;
  const out: SummarySection[] = [];
  const preface = lines.slice(0, at[0].i).join("\n").trim();
  if (preface) out.push({ title: "Summary", label: "Summary", body: preface });
  at.forEach((h, n) => {
    const body = lines.slice(h.i + 1, at[n + 1]?.i ?? lines.length).join("\n").trim();
    out.push({ title: h.title, label: label(h.title), body });
  });
  return out;
}

/** The summary's sections, in order; one "Summary" section when it has no headings. */
export function summarySections(markdown: string): SummarySection[] {
  const text = markdown.replace(/\r\n/g, "\n").trim();
  if (!text) return [];
  const lines = text.split("\n");
  const open = outsideFences(lines);
  // The highest Markdown heading level used at least twice.
  for (const level of [1, 2, 3]) {
    const re = new RegExp(`^#{${level}}\\s+(.+?)\\s*#*\\s*$`);
    const s = splitAt(lines, open, (l) => re.exec(l)?.[1] ?? null);
    if (s) return s;
  }
  // Claude Code: "1. Primary Request and Intent:" on a line of its own.
  const numbered = splitAt(lines, open, (l) => /^\d+\.\s+([A-Z][^:\n]{1,60}):\s*$/.exec(l)?.[1] ?? null);
  if (numbered) return numbered;
  // "Goal:", "Next steps:" on lines of their own.
  const labelled = splitAt(lines, open, (l) => /^([A-Z][A-Za-z /&-]{1,40}):\s*$/.exec(l)?.[1] ?? null);
  if (labelled) return labelled;
  return [{ title: "Summary", label: "Summary", body: text }];
}

// The headings of Kiro's summary template. Kiro's summary was recorded as an ordinary reply
// before Quark read it as a summary; one that opens with Overview and has most of these is one.
const KIRO_SECTIONS = ["Goal", "User Intent", "Decisions", "Technical", "Status", "Next"];

/** An `assistant` entry recorded before the daemon told summaries apart, that is a compaction's summary. */
export function isRecordedSummary(item: TranscriptItem): boolean {
  if (item.role !== "assistant" || !item.text.startsWith("## Overview\n")) return false;
  const found = KIRO_SECTIONS.filter((h) => item.text.includes(`\n## ${h}\n`)).length;
  return found >= 4;
}

/** What the card says about the compaction besides its summary: who, why, and how much. */
export function compactionFacts(info: CompactionInfo | null | undefined): string[] {
  if (!info) return [];
  const k = (t: number) => `${Math.round(t / 1000).toLocaleString()}k`;
  const facts: string[] = [];
  if (info.harness) facts.push(info.harness);
  if (info.trigger === "auto") facts.push("on its own");
  else if (info.trigger === "manual") facts.push("asked to compact");
  if (info.tokens_before != null && info.tokens_after != null) facts.push(`context ${k(info.tokens_before)} → ${k(info.tokens_after)} tokens`);
  else if (info.tokens_before != null) facts.push(`at ${k(info.tokens_before)} tokens`);
  if (info.messages_before != null) facts.push(`replaced ${info.messages_before.toLocaleString()} earlier messages`);
  return facts;
}

/** Whether a compaction recorded at `ts` is the one under way since `since` (epoch ms). */
export function compactedSince(ts: string | undefined | null, since: number | undefined): boolean {
  if (!ts || since === undefined) return false;
  const at = Date.parse(ts);
  // Harness and daemon clocks are the same machine's, but logs round to the second.
  return !Number.isNaN(at) && at >= since - 2_000;
}
