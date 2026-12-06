// The library's pure helpers: who made an artifact, filtering and ordering, the line an agent's
// publish answers with, and reading data artifacts (CSV or a JSON array) into a table.
import type { Artifact, ArtifactComment, CommentAnchor, LibraryKind, Task } from "./api";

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
/** `project` null: every Project's. */
export function libraryList(all: Record<string, Artifact>, project: string | null, f: LibraryFilter = {}): Artifact[] {
  const q = f.q?.trim().toLowerCase();
  return Object.values(all)
    .filter((a) => (project === null || a.project_id === project) && (f.archived || !a.archived_at))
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

type Op = { kind: "ctx" | "del" | "add"; text: string };

/** The shortest line edit from `a` to `b` (Myers' O(ND) algorithm), as kept, deleted and added lines. */
export function lineEdits(a: string[], b: string[]): Op[] {
  const n = a.length, m = b.length, max = n + m, off = max + 1;
  const v = new Int32Array(2 * max + 3);
  const trace: Int32Array[] = [];
  outer: for (let d = 0; d <= max; d++) {
    trace.push(v.slice());
    for (let k = -d; k <= d; k += 2) {
      let x = k === -d || (k !== d && v[off + k - 1] < v[off + k + 1]) ? v[off + k + 1] : v[off + k - 1] + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) { x++; y++; }
      v[off + k] = x;
      if (x >= n && y >= m) break outer;
    }
  }
  // Walk the trace back from the end.
  const ops: Op[] = [];
  let x = n, y = m;
  for (let d = trace.length - 1; d >= 0; d--) {
    const t = trace[d], k = x - y;
    const prevK = k === -d || (k !== d && t[off + k - 1] < t[off + k + 1]) ? k + 1 : k - 1;
    const px = t[off + prevK], py = px - prevK;
    while (x > px && y > py) ops.push({ kind: "ctx", text: a[--x] }), y--;
    if (d > 0) {
      if (x === px) ops.push({ kind: "add", text: b[--y] });
      else ops.push({ kind: "del", text: a[--x] });
    }
  }
  return ops.reverse();
}

const linesOf = (t: string) => (t === "" ? [] : t.replace(/\r\n/g, "\n").replace(/\n$/, "").split("\n"));

/** Two versions' text as a git-style unified diff with `context` lines around each change. */
export function unifiedDiff(before: string, after: string, oldPath: string, newPath: string, context = 3): string {
  const ops = lineEdits(linesOf(before), linesOf(after));
  const out = [`diff --git a/${oldPath} b/${newPath}`, `--- a/${oldPath}`, `+++ b/${newPath}`];
  let i = 0, o = 1, nn = 1;
  while (i < ops.length) {
    if (ops[i].kind === "ctx") { i++; o++; nn++; continue; }
    // A hunk: back up `context` kept lines, then run until `2 * context` kept lines in a row.
    const back = Math.min(context, (() => { let c = 0; for (let j = i - 1; j >= 0 && ops[j].kind === "ctx"; j--) c++; return c; })());
    let start = i - back, os = o - back, ns = nn - back, end = i, quiet = 0;
    while (end < ops.length && quiet < 2 * context + 1) { quiet = ops[end].kind === "ctx" ? quiet + 1 : 0; end++; }
    if (quiet > context) end -= quiet - context;
    const body: string[] = [];
    let oc = 0, nc = 0;
    for (let j = start; j < end; j++) {
      const op = ops[j];
      body.push((op.kind === "ctx" ? " " : op.kind === "del" ? "-" : "+") + op.text);
      if (op.kind !== "add") oc++;
      if (op.kind !== "del") nc++;
    }
    out.push(`@@ -${oc ? os : os - 1},${oc} +${nc ? ns : ns - 1},${nc} @@`, ...body);
    o = os + oc; nn = ns + nc; i = end;
  }
  return out.join("\n") + "\n";
}

/** Markdown cut at its ```mermaid fences, so the diagrams draw between the prose. */
export function splitMermaid(md: string): { kind: "md" | "mermaid"; text: string }[] {
  const out: { kind: "md" | "mermaid"; text: string }[] = [];
  const fence = /^(`{3,}|~{3,})[ \t]*mermaid[ \t]*\r?\n([\s\S]*?)^\1[ \t]*$/gm;
  let at = 0;
  for (let m; (m = fence.exec(md)); ) {
    if (m.index > at) out.push({ kind: "md", text: md.slice(at, m.index) });
    out.push({ kind: "mermaid", text: m[2] });
    at = m.index + m[0].length;
  }
  if (at < md.length) out.push({ kind: "md", text: md.slice(at) });
  return out.filter((p) => p.kind === "mermaid" || p.text.trim());
}

/** What a comment says to the agent it is sent to: an About line the transcript shows as the
 *  artifact's card, the comment with its version and quote, and how to close it. */
export function commentMessage(a: Pick<Artifact, "title" | "project_id" | "slug">, c: Pick<ArtifactComment, "id" | "version" | "body" | "anchor">, link: string): string {
  const on = c.anchor?.quote ? `, on "${c.anchor.quote.replace(/\s+/g, " ").trim()}"` : "";
  return [
    `About "${a.title}" (${link}):`,
    `Comment ${c.id} on version ${c.version}${on}:`,
    c.body.trim(),
    "",
    `Publish a new version if it needs a change, then resolve_comment ${c.id} with a note saying what you did.`,
  ].join("\n");
}

const AROUND = 32;

/** A comment anchor for `quote` found in `text`: the quote with a little text either side, or the
 *  quote alone when it is not in the text. Null for an empty selection. */
export function anchorFor(text: string, quote: string): CommentAnchor | null {
  const q = quote.replace(/\s+/g, " ").trim().slice(0, 500);
  if (!q) return null;
  const flat = text.replace(/\s+/g, " ");
  const at = flat.indexOf(q);
  if (at < 0) return { quote: q };
  const prefix = flat.slice(Math.max(0, at - AROUND), at);
  const suffix = flat.slice(at + q.length, at + q.length + AROUND);
  return { quote: q, ...(prefix ? { prefix } : {}), ...(suffix ? { suffix } : {}) };
}

/** Comments with the ones still waiting first, then the newest. */
export function orderComments(list: ArtifactComment[]): ArtifactComment[] {
  const rank = (c: ArtifactComment) => (c.state === "resolved" ? 1 : 0);
  return [...list].sort((x, y) => rank(x) - rank(y) || y.created_at.localeCompare(x.created_at));
}
