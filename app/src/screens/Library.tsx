// The Library tab: every document, page, diagram and file the coordinator, its workers or you
// published to the Project, as a grid of cards or a list, pinned first. A card opens the artifact
// beside the coordinator; with a slug in the URL the artifact shows here at full width. The same
// list, across every Project, is the All projects library.
import React, { useEffect, useMemo, useRef, useState } from "react";
import { api, LIBRARY_KINDS, type Artifact, type LibraryKind } from "../api";
import { go, href } from "../nav";
import { loadArchivedArtifacts, putArtifact, useStore } from "../store";
import { ago, errText } from "../util";
import { ArtifactCard, Button, cx, Icon, KIND_LABEL, KindMark, ProjectLabel, Row, SegmentedControl, Select, TextInput, Toggle } from "../ui";
import { ArtifactView } from "../components/artifacts/ArtifactView";
import { Unavailable } from "../components/Unavailable";
import { openArtifact } from "../shell/projectPanel";
import { libraryList, makerOf, type MakerKind } from "../artifacts";
import { useLabels } from "../persona";
import { officeOf } from "../projectGroups";

type Filter = "all" | LibraryKind;

export function Library({ project: pid, slug }: { project: string; slug?: string }) {
  if (slug) return <div className="library-full"><ArtifactView key={slug} pid={pid} slug={slug} full /></div>;
  return <LibraryGrid pid={pid} />;
}

/** The All projects library: every Project's artifacts, searchable. */
export function AllLibraries() {
  return (
    <div className="screen library-all">
      <header className="library-all-head"><h1>Library</h1><span className="faint">Every project's artifacts</span></header>
      <LibraryGrid pid={null} />
    </div>
  );
}

type View = "grid" | "list";
const VIEW_KEY = "quark.libraryView";

/** `pid` null: every Project's. */
function LibraryGrid({ pid }: { pid: string | null }) {
  const all = useStore((s) => s.artifacts);
  const tasks = useStore((s) => s.tasks);
  const projects = useStore((s) => s.projects);
  const l = useLabels(pid);
  const [view, setViewState] = useState<View>(() => (localStorage.getItem(VIEW_KEY) === "list" ? "list" : "grid"));
  const setView = (v: View) => { setViewState(v); try { localStorage.setItem(VIEW_KEY, v); } catch { /* private mode */ } };
  const [by, setBy] = useState<MakerKind | "all">("all");
  const [status, setStatus] = useState<"ok" | "unavailable" | string>("ok");
  const [kind, setKind] = useState<Filter>("all");
  const [q, setQ] = useState("");
  const [archived, setArchived] = useState(false);
  const [adding, setAdding] = useState<string | null>(null);
  const file = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (archived) loadArchivedArtifacts(pid ?? undefined).then(setStatus, (e) => setStatus(errText(e)));
  }, [pid, archived]);

  const mine = useMemo(() => libraryList(all, pid, { archived: true }), [all, pid]);
  const counts = useMemo(() => {
    const c: Partial<Record<LibraryKind, number>> = {};
    for (const a of mine) if (!a.archived_at) c[a.kind] = (c[a.kind] ?? 0) + 1;
    return c;
  }, [mine]);
  const shown = useMemo(() => libraryList(all, pid, { kind, q, archived, by }), [all, pid, kind, q, archived, by]);
  const pinned = shown.filter((a) => a.pinned), rest = shown.filter((a) => !a.pinned);
  // A team reads its program office's library here; changing it happens in the office.
  const office = pid ? officeOf(projects, pid) : null;
  const fromOffice = useMemo(() => office ? libraryList(all, office.id, { kind, q, by }) : [], [all, office, kind, q, by]);

  if (status === "unavailable") return <Unavailable what="The library" endpoint={pid ? `/v1/projects/${pid}/artifacts` : "/v1/artifacts"} />;

  const open = (a: Artifact) => { openArtifact(a.project_id, a.slug); go({ name: "artifact", project: a.project_id, slug: a.slug }); };
  const makerLabel = (a: Artifact) => makerOf(a.created_by, tasks, l.Role("coordinator")).label;
  const add = (f: File | undefined) => {
    if (!f || !pid) return;
    setAdding(`Adding ${f.name}…`);
    const title = f.name.replace(/\.[^.]+$/, "") || f.name;
    api.addArtifact(pid, f, { name: f.name, title })
      .then((r) => { putArtifact(r.artifact); setAdding(null); }, (e) => setAdding(errText(e)));
  };
  const card = (a: Artifact) => view === "grid" ? (
    <ArtifactCard key={a.id} kind={a.kind} title={a.title} summary={a.summary ?? undefined} maker={makerLabel(a)} project={pid ? undefined : a.project_id}
      version={a.current_version} updated={ago(a.updated_at)} pinned={a.pinned} archived={!!a.archived_at}
      href={href({ name: "artifact", project: a.project_id, slug: a.slug })} onOpen={() => open(a)} />
  ) : (
    <Row key={a.id} href={href({ name: "artifact", project: a.project_id, slug: a.slug })} lead={<KindMark kind={a.kind} size={20} />} testid="artifact-row"
      title={a.title} sub={<>{!pid && <><ProjectLabel project={a.project_id} size="sm" /> · </>}{`${KIND_LABEL[a.kind]} · v${a.current_version} · ${makerLabel(a)}${a.archived_at ? " · Archived" : ""}`}</>}
      trail={<span className="faint artifact-row-when">{ago(a.updated_at)}</span>} onClick={() => openArtifact(a.project_id, a.slug)} />
  );
  const items = (list: Artifact[]) => <div className={view === "grid" ? "artifact-grid" : "artifact-list"}>{list.map(card)}</div>;

  return (
    <div className="library" data-testid="library">
      <div className="library-bar">
        <div className="library-filters" role="tablist" aria-label="Kind">
          {(["all", ...LIBRARY_KINDS] as Filter[]).filter((t) => t === "all" || counts[t] || kind === t).map((t) => (
            <button key={t} role="tab" aria-selected={kind === t} className={cx("library-filter", kind === t && "on")}
              onClick={() => setKind(t)} data-testid={`library-filter-${t}`}>
              {t === "all" ? "All" : KIND_LABEL[t]}
              {t !== "all" && <span className="faint">{counts[t] ?? 0}</span>}
            </button>
          ))}
        </div>
        <span className="spacer" />
        <Select aria-label="Made by" value={by} onValueChange={(v) => setBy(v as MakerKind | "all")}>
          <option value="all">Made by anyone</option>
          <option value="coordinator">Made by the {l.role("coordinator")}</option>
          <option value="worker">Made by {l.role("worker")}s</option>
          <option value="user">Made by you</option>
        </Select>
        <TextInput className="library-search" aria-label="Search the library" placeholder="Search" value={q} onChange={(e) => setQ(e.target.value)} />
        <span className="library-archived"><Toggle checked={archived} onCheckedChange={setArchived} label="Show archived artifacts" testid="library-archived" />Archived</span>
        <SegmentedControl label="View" value={view} onChange={setView} testid="library-view"
          segments={[{ value: "grid", label: "Grid", icon: <Icon name="grid" />, iconOnly: true }, { value: "list", label: "List", icon: <Icon name="list" />, iconOnly: true }]} />
        {pid && <>
          <Button onClick={() => file.current?.click()} data-testid="library-add"><Icon name="plus" />Add file</Button>
          <input ref={file} type="file" hidden onChange={(e) => { add(e.target.files?.[0]); e.target.value = ""; }} data-testid="library-file" />
        </>}
      </div>
      {adding && <div className="library-note" role="status">{adding}</div>}
      {status !== "ok" && <div className="library-note" role="alert">{status}</div>}
      {!mine.length && (
        <div className="library-empty" data-testid="library-empty">
          <p>Nothing in the library yet.</p>
          <p className="faint">Reports, plans, pages and diagrams that the {l.role("coordinator")} or its workers publish land here, versioned in the Project repo. Ask the {l.role("coordinator")} to write one up, or add a file.</p>
        </div>
      )}
      {pinned.length > 0 && <section className="library-section">
        <h3 className="library-section-head">Pinned</h3>
        {items(pinned)}
      </section>}
      {rest.length > 0 && <section className="library-section">
        {pinned.length > 0 && <h3 className="library-section-head">Everything else</h3>}
        {items(rest)}
      </section>}
      {mine.length > 0 && !shown.length && <p className="library-note faint">Nothing matches.</p>}
      {office && fromOffice.length > 0 && <section className="library-section" data-testid="library-office">
        <h3 className="library-section-head">From the program office, <ProjectLabel project={office.id} size="sm" /></h3>
        <div className={view === "grid" ? "artifact-grid" : "artifact-list"}>{fromOffice.map(card)}</div>
      </section>}
    </div>
  );
}
