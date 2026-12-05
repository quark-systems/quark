// The library's pure helpers: who made an artifact, filtering and ordering, the line an agent's
// publish answers with, and reading data artifacts (CSV or a JSON array) into a table.
import type { Artifact, LibraryKind, Task } from "./api";

export { KIND_LABEL } from "./ui/ArtifactCard";

export type MakerKind = "coordinator" | "worker" | "user";
export interface Maker { kind: MakerKind; label: string; taskId?: string }

/** Who made an artifact or a version, in the app's words. */
export function makerOf(createdBy: string, tasks: Record<string, Pick<Task, "title">>, coordinator = "Coordinator"): Maker {
  if (createdBy === "coordinator") return { kind: "coordinator", label: coordinator };
  if (createdBy.startsWith("task:")) {
    const taskId = createdBy.slice(5);
    return { kind: "worker", label: tasks[taskId]?.title ?? "A worker", taskId };
  }
  return { kind: "user", label: "You" };
}

export interface LibraryFilter { kind?: LibraryKind | "all"; by?: MakerKind | "all"; q?: string; archived?: boolean }

/** A Project's artifacts that match `f`, pinned first, then the most recently changed. */
export function libraryList(all: Record<string, Artifact>, project: string, f: LibraryFilter = {}): Artifact[] {
  const q = f.q?.trim().toLowerCase();
  return Object.values(all)
    .filter((a) => a.project_id === project && (f.archived || !a.archived_at))
    .filter((a) => !f.kind || f.kind === "all" || a.kind === f.kind)
    .filter((a) => !f.by || f.by === "all" || makerKind(a.created_by) === f.by)
    .filter((a) => !q || a.title.toLowerCase().includes(q) || a.slug.includes(q) || (a.summary ?? "").toLowerCase().includes(q))
    .sort((a, b) => Number(b.pinned) - Number(a.pinned) || b.updated_at.localeCompare(a.updated_at) || a.id.localeCompare(b.id));
}

function makerKind(createdBy: string): MakerKind {
  return createdBy === "coordinator" ? "coordinator" : createdBy.startsWith("task:") ? "worker" : "user";
}

/** A Project's artifact by its slug (or id). */
export function artifactBySlug(all: Record<string, Artifact>, project: string, slug: string): Artifact | undefined {
  return all[slug] ?? Object.values(all).find((a) => a.project_id === project && a.slug === slug);
}

/** A task's artifacts, newest first. */
export function taskArtifacts(all: Record<string, Artifact>, taskId: string): Artifact[] {
  return Object.values(all).filter((a) => a.task_id === taskId && !a.archived_at).sort((a, b) => b.updated_at.localeCompare(a.updated_at));
}

/** What quarkd answers a publish with: `Published doc "Plan" as plan version 2 (art_…, library/plan/plan.md).` */
export interface PublishedLine { kind: LibraryKind; title: string; slug: string; version: number; id: string }

const PUBLISHED = /^Published (doc|page|diagram|image|data|file) "(.*)" as ([a-z0-9-]+) version (\d+) \((art_[0-9a-z]+),/;

/** The artifact a tool result says was published, if it says so. */
export function parsePublished(text: string | null | undefined): PublishedLine | null {
  const m = PUBLISHED.exec((text ?? "").trim());
  return m ? { kind: m[1] as LibraryKind, title: m[2], slug: m[3], version: Number(m[4]), id: m[5] } : null;
}

export interface Table { columns: string[]; rows: string[][]; truncated: boolean }

const MAX_ROWS = 2000;

/** RFC 4180 CSV (or TSV with `sep`): quoted fields, doubled quotes, newlines inside quotes. */
export function parseCsv(text: string, sep = ","): string[][] {
  const rows: string[][] = [];
  let row: string[] = [], field = "", quoted = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (quoted) {
      if (c === '"' && text[i + 1] === '"') { field += '"'; i++; }
      else if (c === '"') quoted = false;
      else field += c;
    } else if (c === '"' && field === "") quoted = true;
    else if (c === sep) { row.push(field); field = ""; }
    else if (c === "\n" || c === "\r") {
      if (c === "\r" && text[i + 1] === "\n") i++;
      row.push(field); rows.push(row); row = []; field = "";
    } else field += c;
  }
  if (field !== "" || row.length) { row.push(field); rows.push(row); }
  return rows;
}

const cell = (v: unknown): string => v === null || v === undefined ? "" : typeof v === "object" ? JSON.stringify(v) : String(v);

/** A data artifact as a table: CSV/TSV with a header row, or a JSON array of objects or of rows. */
export function toTable(text: string, fileName: string): Table | null {
  const ext = fileName.split(".").pop()?.toLowerCase();
  if (ext === "json") {
    let v: unknown;
    try { v = JSON.parse(text); } catch { return null; }
    if (!Array.isArray(v)) return null;
    const truncated = v.length > MAX_ROWS;
    const items = v.slice(0, MAX_ROWS);
    if (items.every((x) => Array.isArray(x))) {
      const width = Math.max(0, ...items.map((x) => (x as unknown[]).length));
      return { columns: Array.from({ length: width }, (_, i) => String(i + 1)), rows: items.map((x) => (x as unknown[]).map(cell)), truncated };
    }
    const columns: string[] = [];
    for (const x of items) if (x && typeof x === "object") for (const k of Object.keys(x)) if (!columns.includes(k)) columns.push(k);
    if (!columns.length) return { columns: ["value"], rows: items.map((x) => [cell(x)]), truncated };
    return { columns, rows: items.map((x) => columns.map((k) => cell(x && typeof x === "object" ? (x as Record<string, unknown>)[k] : undefined))), truncated };
  }
  const all = parseCsv(text, ext === "tsv" ? "\t" : ",").filter((r) => r.some((c) => c !== ""));
  if (!all.length) return { columns: [], rows: [], truncated: false };
  const [columns, ...rest] = all;
  return { columns, rows: rest.slice(0, MAX_ROWS), truncated: rest.length > MAX_ROWS };
}

/** Rows ordered by `column`, numbers as numbers, then filtered to those containing `q`. */
export function sortRows(rows: string[][], column: number | null, desc: boolean, q = ""): string[][] {
  const needle = q.trim().toLowerCase();
  const kept = needle ? rows.filter((r) => r.some((c) => c.toLowerCase().includes(needle))) : rows;
  if (column === null) return kept;
  const num = (s: string) => (s.trim() !== "" && !Number.isNaN(Number(s)) ? Number(s) : null);
  return [...kept].sort((a, b) => {
    const x = a[column] ?? "", y = b[column] ?? "";
    const nx = num(x), ny = num(y);
    const r = nx !== null && ny !== null ? nx - ny : x.localeCompare(y);
    return desc ? -r : r;
  });
}
