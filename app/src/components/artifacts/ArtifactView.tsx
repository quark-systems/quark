// One artifact from the Project's library: its header (kind, title, version, who made it), its
// content shown by kind, and its versions. It opens beside the coordinator as a project panel tab,
// or at full width from the Library (Expand).
import React, { useEffect, useMemo, useRef, useState } from "react";
import { api, artifactContentUrl, currentSignin, daemonFetch, pageUrl, signinMovedSince, type Artifact, type ArtifactVersion } from "../../api";
import { href } from "../../nav";
import { loadArtifactComments, putArtifact, useStore } from "../../store";
import { ago, errText } from "../../util";
import { downloadLink } from "../../downloads";
import { artifactBySlug, makerOf, sortRows, splitMermaid, taskArtifacts, toTable } from "../../artifacts";
import { useLabels } from "../../persona";
import { ArtifactCompare, ArtifactEditor } from "./ArtifactTools";
import { MermaidDiagram } from "./Mermaid";
import { Threaded } from "./Threaded";
import { BeadMarkdown, Button, ButtonLink, buttonClass, Icon, IconButton, KIND_LABEL, KindMark, Row, SectionLabel, Select } from "../../ui";
import { Discuss } from "../sidechat/ChatsPanel";

/** The library entry for `slug`, fetching it once when the store does not have it (an archived one). */
export function useArtifact(pid: string, slug: string): { artifact: Artifact | undefined; missing: boolean } {
  const stored = useStore((s) => artifactBySlug(s.artifacts, pid, slug));
  const [missing, setMissing] = useState(false);
  useEffect(() => {
    if (stored) return;
    let live = true;
    api.artifact(pid, slug).then((a) => { if (live) putArtifact(a); }, () => { if (live) setMissing(true); });
    return () => { live = false; };
  }, [pid, slug, !!stored]); // eslint-disable-line react-hooks/exhaustive-deps
  return { artifact: stored, missing: missing && !stored };
}

const baseName = (path: string) => path.split("/").pop() ?? path;

export function ArtifactView({ pid, slug, full = false }: { pid: string; slug: string; full?: boolean }) {
  const { artifact: a, missing } = useArtifact(pid, slug);
  const tasks = useStore((s) => s.tasks);
  const l = useLabels(pid);
  const [picked, setPicked] = useState<number | null>(null);
  const [versions, setVersions] = useState<ArtifactVersion[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [mode, setMode] = useState<"view" | "compare" | "edit">("view");
  const [showThreads, setShowThreads] = useState(true);
  const bodyRef = useRef<HTMLDivElement>(null);
  const loaded = useStore((s) => (a ? s.artifactComments[a.id] : undefined));
  const waiting = (loaded ?? []).filter((c) => c.state !== "resolved").length;
  const current = a?.current_version;
  useEffect(() => { if (a) void loadArtifactComments(pid, a.id).catch(() => undefined); }, [pid, a?.id]); // eslint-disable-line react-hooks/exhaustive-deps
  // A new version shows itself; an older one stays picked until you pick again.
  useEffect(() => { setPicked(null); }, [current]);
  useEffect(() => {
    if (!a) return;
    let live = true;
    api.artifactVersions(pid, a.id).then((v) => { if (live) setVersions(v); }, () => { if (live) setVersions(null); });
    return () => { live = false; };
  }, [pid, a?.id, current]); // eslint-disable-line react-hooks/exhaustive-deps

  if (!a) return <div className="empty" data-testid="artifact-missing">{missing ? "This artifact is not in the library." : "Loading…"}</div>;
  const n = picked ?? a.current_version;
  const shown = versions?.find((v) => v.n === n);
  const old = n !== a.current_version;
  const file = shown ? baseName(shown.path) : a.file_name;
  const maker = makerOf(shown?.created_by ?? a.created_by, tasks, l.Role("coordinator"));
  const text = isText(file, shown?.mime ?? a.mime);
  const canCompare = text && !!versions && versions.length > 1 && n > Math.min(...versions.map((v) => v.n));
  const page = mode === "view" && /\.html?$/i.test(file);

  const act = (f: () => Promise<Artifact>) => {
    setError(null); setBusy(true);
    f().then((r) => { putArtifact(r); setBusy(false); }, (e) => { setError(errText(e)); setBusy(false); });
  };
  // Restoring copies the old version's bytes as a new version on top of the current one.
  const restore = () => act(async () => {
    const body = await api.artifactContent(pid, a.id, n);
    const r = await api.addArtifactVersion(pid, a.id, body, { name: file, base: a.current_version, note: `Restored version ${n}` });
    return r.artifact;
  });

  return (
    <div className={"artifact-view" + (full ? " full" : "")} data-testid="artifact-view">
      <header className="artifact-view-head">
        <KindMark kind={a.kind} size={24} />
        <div className="artifact-view-title">
          <h2 className="ellipsis" title={a.title}>{a.title}</h2>
          <div className="artifact-view-meta">
            <span>{KIND_LABEL[a.kind]}</span>
            {maker.taskId ? <a href={href({ name: "task", id: maker.taskId })}>{maker.label}</a> : <span>{maker.label}</span>}
            <span>{ago(shown?.created_at ?? a.updated_at)}</span>
            {a.archived_at && <span>Archived</span>}
          </div>
        </div>
        <div className="artifact-view-actions">
          <Discuss pid={pid} anchor={{ kind: "artifact", id: a.slug, title: a.title }} alt={a.id} />
          {versions && versions.length > 1 ? (
            <Select aria-label="Version" value={String(n)} onValueChange={(v) => setPicked(Number(v))}>
              {versions.map((v) => <option key={v.n} value={String(v.n)}>{`v${v.n}${v.n === a.current_version ? " (current)" : ""}`}</option>)}
            </Select>
          ) : <span className="artifact-view-version" data-testid="artifact-version">v{a.current_version}</span>}
          {canCompare && <IconButton label="Compare with an earlier version" aria-pressed={mode === "compare"} kind={mode === "compare" ? "secondary" : "quiet"}
            onClick={() => setMode(mode === "compare" ? "view" : "compare")} data-testid="artifact-compare-toggle"><Icon name="compare" /></IconButton>}
          {text && !old && mode !== "edit" && <IconButton label="Edit" onClick={() => setMode("edit")} data-testid="artifact-edit"><Icon name="edit" /></IconButton>}
          <IconButton label={showThreads ? "Hide comment threads" : "Show comment threads"} aria-pressed={showThreads} kind={showThreads ? "secondary" : "quiet"}
            data-testid="artifact-comments-toggle" onClick={() => setShowThreads(!showThreads)}>
            <Icon name="comment" />{waiting > 0 && <span className="artifact-comment-count" data-testid="artifact-comment-count">{waiting}</span>}
          </IconButton>
          <IconButton label={a.pinned ? "Unpin" : "Pin"} aria-pressed={a.pinned} disabled={busy}
            onClick={() => act(() => api.updateArtifact(pid, a.id, { pinned: !a.pinned }))} data-testid="artifact-pin"><Icon name="pin" /></IconButton>
          <a className={buttonClass("quiet", undefined, true)} {...downloadLink(artifactContentUrl(pid, a.id, n), file, (e) => setError(errText(e)))} aria-label="Download" title="Download" data-testid="artifact-download"><Icon name="download" /></a>
          {full
            ? <ButtonLink kind="quiet" href={href({ name: "artifact", project: pid, slug: a.slug })} data-testid="artifact-collapse"><Icon name="collapse" />Beside the {l.role("coordinator")}</ButtonLink>
            : <ButtonLink kind="quiet" href={href({ name: "library", project: pid, slug: a.slug })} data-testid="artifact-expand"><Icon name="expand" />Expand</ButtonLink>}
        </div>
      </header>
      {old && (
        <div className="artifact-view-old" data-testid="artifact-old-version">
          <span>You are looking at version {n} of {a.current_version}{shown?.note ? `: ${shown.note}` : "."}</span>
          <Button onClick={restore} disabled={busy} data-testid="artifact-restore"><Icon name="restore" />Restore this version</Button>
        </div>
      )}
      {error && <div className="artifact-view-error" role="alert">{error}</div>}
      {a.summary && !old && <p className="artifact-view-summary">{a.summary}</p>}
      <Threaded artifact={a} n={n} page={page} show={showThreads && mode === "view"} onShow={() => setShowThreads(true)} threads={loaded ?? []} bodyRef={bodyRef}
        render={(onFrame) => (
          mode === "edit" ? <ArtifactEditor key={a.id} artifact={a} onDone={() => setMode("view")} />
            : mode === "compare" && canCompare && versions ? <ArtifactCompare artifact={a} versions={versions} n={n} />
            : <ArtifactBody key={a.id} artifact={a} n={n} file={file} mime={shown?.mime ?? a.mime} bytes={shown?.bytes ?? a.bytes} onFrame={onFrame} />
        )} />
      <footer className="artifact-view-foot">
        <span className="mono ellipsis" title={shown?.path}>{shown?.path ?? `library/${a.slug}/${a.file_name}`}</span>
        <span className="spacer" />
        <Button kind="quiet" disabled={busy} onClick={() => act(() => api.updateArtifact(pid, a.id, { archived: !a.archived_at }))} data-testid="artifact-archive">
          <Icon name="archive" />{a.archived_at ? "Bring back" : "Archive"}
        </Button>
      </footer>
    </div>
  );
}

const IMAGE = /\.(png|jpe?g|gif|webp|svg)$/i;
const TEXT = /\.(md|markdown|txt|csv|tsv|json|ya?ml|toml|mmd|mermaid|dot|log|html?|xml|svg|[jt]sx?|rs|py|go|sh|css)$/i;
/** Whether a version is text a person can read in a diff and edit (SVG included). */
const isText = (file: string, mime: string) => TEXT.test(file) || mime.startsWith("text/") || mime === "application/json" || mime === "image/svg+xml";

/** The content of one version, as its kind reads best. */
function ArtifactBody({ artifact: a, n, file, mime, bytes, onFrame }: {
  artifact: Artifact; n: number; file: string; mime: string; bytes: number; onFrame?: (f: HTMLIFrameElement | null) => void;
}) {
  const pid = a.project_id;
  const url = artifactContentUrl(pid, a.id, n);
  const image = IMAGE.test(file) || mime.startsWith("image/");
  const textual = !image && isText(file, mime);
  const text = useFetched(textual ? url : null, "text");
  const blob = useFetched(image ? url : null, "blob", file.toLowerCase().endsWith(".svg") ? "image/svg+xml" : mime);

  if (image) {
    // SVG goes through an <img> from a blob URL, so its scripts never run.
    if (blob.error) return <div className="empty">{blob.error}</div>;
    return blob.value ? <img className="artifact-image" src={blob.value} alt={a.title} data-testid="artifact-image" /> : <div className="empty">Loading…</div>;
  }
  if (!textual) {
    return (
      <div className="empty" data-testid="artifact-file">
        {file} · {formatBytes(bytes)}. <a {...downloadLink(url, file)}>Download</a> to open it.
      </div>
    );
  }
  if (text.error) return <div className="empty">{text.error}</div>;
  if (text.value === null) return <div className="empty">Loading…</div>;
  if (/\.html?$/i.test(file)) return <Page artifact={a} n={n} html={text.value} onFrame={onFrame} />;
  if (/\.(mmd|mermaid)$/i.test(file)) return <MermaidDiagram source={text.value} title={a.title} />;
  return <TextBody file={file} text={text.value} project={pid} />;
}

let sandbox: Promise<string | null> | null = null;
/** The page sandbox's origin, asked once; null on a daemon without one. */
function useSandboxOrigin(): string | null | undefined {
  const [origin, setOrigin] = useState<string | null | undefined>(undefined);
  useEffect(() => {
    sandbox ??= api.artifactSandbox().then((r) => r.origin, () => null);
    let live = true;
    sandbox.then((o) => { if (live) setOrigin(o); });
    return () => { live = false; };
  }, []);
  return origin;
}

/** An HTML page: live from the sandbox's own origin, its scripts running with no network, no
 *  forms, no popups and no access to the app. Without a sandbox it shows as a static document. */
function Page({ artifact: a, n, html, onFrame }: { artifact: Artifact; n: number; html: string; onFrame?: (f: HTMLIFrameElement | null) => void }) {
  const origin = useSandboxOrigin();
  if (origin === undefined) return <div className="empty">Loading…</div>;
  return origin
    ? <iframe ref={onFrame} className="artifact-frame" title={a.title} src={pageUrl(origin, a.project_id, a.id, n)} sandbox="allow-scripts" referrerPolicy="no-referrer" data-testid="artifact-frame" data-live="true" />
    : <iframe className="artifact-frame" title={a.title} srcDoc={html} sandbox="" referrerPolicy="no-referrer" data-testid="artifact-frame" data-live="false" />;
}

/** A document: markdown, with its mermaid blocks drawn as diagrams. */
function Prose({ text, project }: { text: string; project: string }) {
  const parts = useMemo(() => splitMermaid(text), [text]);
  if (parts.length === 1 && parts[0].kind === "md") return <BeadMarkdown className="md artifact-prose" text={text} project={project} data-testid="artifact-prose" />;
  return (
    <div className="md artifact-prose" data-testid="artifact-prose">
      {parts.map((p, i) => p.kind === "md" ? <BeadMarkdown key={i} text={p.text} project={project} />
        : <MermaidDiagram key={i} source={p.text} title={`Diagram ${i + 1}`} />)}
    </div>
  );
}

function TextBody({ file, text, project }: { file: string; text: string; project: string }) {
  const ext = file.toLowerCase().split(".").pop() ?? "";
  const table = useMemo(() => (ext === "csv" || ext === "tsv" || ext === "json" ? toTable(text, file) : null), [ext, text, file]);
  const pretty = useMemo(() => {
    if (ext !== "json") return text;
    try { return JSON.stringify(JSON.parse(text), null, 2); } catch { return text; }
  }, [ext, text]);
  if (ext === "md" || ext === "markdown") return <Prose text={text} project={project} />;
  if (table && table.columns.length) return <DataTable table={table} />;
  return <pre className="artifact-code" data-testid="artifact-code">{pretty}</pre>;
}

/** A data artifact as a table: click a heading to sort by it, type to filter rows. */
function DataTable({ table }: { table: NonNullable<ReturnType<typeof toTable>> }) {
  const [sort, setSort] = useState<{ col: number | null; desc: boolean }>({ col: null, desc: false });
  const [q, setQ] = useState("");
  const rows = useMemo(() => sortRows(table.rows, sort.col, sort.desc, q), [table, sort, q]);
  const by = (i: number) => setSort((s) => (s.col === i ? { col: i, desc: !s.desc } : { col: i, desc: false }));
  return (
    <div className="artifact-table-wrap">
      <div className="artifact-table-bar">
        <input className="artifact-table-filter" aria-label="Filter rows" placeholder="Filter rows" value={q} onChange={(e) => setQ(e.target.value)} />
        <span className="faint">{rows.length} of {table.rows.length} rows{table.truncated ? " (first rows only)" : ""}</span>
      </div>
      <table className="artifact-table" data-testid="artifact-table">
        <thead><tr>{table.columns.map((c, i) => (
          <th key={i} aria-sort={sort.col === i ? (sort.desc ? "descending" : "ascending") : undefined}>
            <button type="button" onClick={() => by(i)}>{c}{sort.col === i ? (sort.desc ? " ↓" : " ↑") : ""}</button>
          </th>
        ))}</tr></thead>
        <tbody>{rows.map((r, i) => <tr key={i}>{table.columns.map((_, j) => <td key={j}>{r[j] ?? ""}</td>)}</tr>)}</tbody>
      </table>
    </div>
  );
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

/** A URL's content as text, or as an object URL for a blob (revoked when it changes). */
/** `type` relabels a blob: the daemon serves SVG as plain text, which an <img> would not draw. */
function useFetched(url: string | null, as: "text" | "blob", type?: string): { value: string | null; error: string | null } {
  const [state, setState] = useState<{ value: string | null; error: string | null }>({ value: null, error: null });
  useEffect(() => {
    // Text stays on screen while the next version loads, so a new version paints in place.
    setState((s) => (as === "text" && url ? { value: s.value, error: null } : { value: null, error: null }));
    if (!url) return;
    let live = true, made: string | null = null;
    const askedSignin = currentSignin();
    daemonFetch(url).then(async (r) => {
      if (signinMovedSince(askedSignin)) return;
      if (!r.ok) throw new Error(`Could not read it (${r.status}).`);
      const v = as === "text" ? await r.text() : (made = URL.createObjectURL(new Blob([await r.blob()], type ? { type } : {})));
      if (signinMovedSince(askedSignin)) return;
      if (live) setState({ value: v, error: null });
    }).catch((e) => { if (live && !signinMovedSince(askedSignin)) setState({ value: null, error: errText(e) }); });
    return () => { live = false; if (made) URL.revokeObjectURL(made); };
  }, [url, as, type]);
  return state;
}

/** What a worker put in the library, newest first, each opening beside the coordinator. Nothing when it published nothing. */
export function WorkerArtifacts({ taskId }: { taskId: string }) {
  const all = useStore((s) => s.artifacts);
  const list = useMemo(() => taskArtifacts(all, taskId), [all, taskId]);
  if (!list.length) return null;
  return (
    <section className="worker-artifacts" data-testid="worker-artifacts">
      <SectionLabel>Published to the library</SectionLabel>
      {list.map((a) => (
        <Row key={a.id} href={href({ name: "artifact", project: a.project_id, slug: a.slug })} lead={<KindMark kind={a.kind} size={20} />}
          title={a.title} sub={`${KIND_LABEL[a.kind]} · v${a.current_version} · ${ago(a.updated_at)}`} testid="worker-artifact" />
      ))}
    </section>
  );
}
