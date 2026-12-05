// The Library tab: every document, page, diagram and file the coordinator, its workers or you
// published to the Project, as a grid of cards, pinned first. A card opens the artifact beside the
// coordinator; with a slug in the URL the artifact shows here at full width.
import React, { useEffect, useMemo, useRef, useState } from "react";
import { api, LIBRARY_KINDS, type Artifact, type LibraryKind } from "../api";
import { go, href } from "../nav";
import { loadArchivedArtifacts, putArtifact, useStore } from "../store";
import { ago, errText } from "../util";
import { ArtifactCard, Button, cx, Icon, KIND_LABEL, TextInput, Toggle } from "../ui";
import { ArtifactView } from "../components/artifacts/ArtifactView";
import { Unavailable } from "../components/Unavailable";
import { openArtifact } from "../shell/projectPanel";
import { libraryList, makerOf } from "../artifacts";
import { useLabels } from "../persona";

type Filter = "all" | LibraryKind;

export function Library({ project: pid, slug }: { project: string; slug?: string }) {
  if (slug) return <div className="library-full"><ArtifactView key={slug} pid={pid} slug={slug} full /></div>;
  return <LibraryGrid pid={pid} />;
}

function LibraryGrid({ pid }: { pid: string }) {
  const all = useStore((s) => s.artifacts);
  const tasks = useStore((s) => s.tasks);
  const l = useLabels(pid);
  const [status, setStatus] = useState<"ok" | "unavailable" | string>("ok");
  const [kind, setKind] = useState<Filter>("all");
  const [q, setQ] = useState("");
  const [archived, setArchived] = useState(false);
  const [adding, setAdding] = useState<string | null>(null);
  const file = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (archived) loadArchivedArtifacts(pid).then(setStatus, (e) => setStatus(errText(e)));
  }, [pid, archived]);

  const mine = useMemo(() => libraryList(all, pid, { archived: true }), [all, pid]);
  const counts = useMemo(() => {
    const c: Partial<Record<LibraryKind, number>> = {};
    for (const a of mine) if (!a.archived_at) c[a.kind] = (c[a.kind] ?? 0) + 1;
    return c;
  }, [mine]);
  const shown = useMemo(() => libraryList(all, pid, { kind, q, archived }), [all, pid, kind, q, archived]);
  const pinned = shown.filter((a) => a.pinned), rest = shown.filter((a) => !a.pinned);

  if (status === "unavailable") return <Unavailable what="The library" endpoint={`/v1/projects/${pid}/artifacts`} />;

  const open = (a: Artifact) => { openArtifact(pid, a.slug); go({ name: "artifact", project: pid, slug: a.slug }); };
  const add = (f: File | undefined) => {
    if (!f) return;
    setAdding(`Adding ${f.name}…`);
    const title = f.name.replace(/\.[^.]+$/, "") || f.name;
    api.addArtifact(pid, f, { name: f.name, title })
      .then((r) => { putArtifact(r.artifact); setAdding(null); }, (e) => setAdding(errText(e)));
  };
  const card = (a: Artifact) => (
    <ArtifactCard key={a.id} kind={a.kind} title={a.title} summary={a.summary ?? undefined} maker={makerOf(a.created_by, tasks, l.Role("coordinator")).label}
      version={a.current_version} updated={ago(a.updated_at)} pinned={a.pinned} archived={!!a.archived_at}
      href={href({ name: "artifact", project: pid, slug: a.slug })} onOpen={() => open(a)} />
  );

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
        <TextInput className="library-search" aria-label="Search the library" placeholder="Search" value={q} onChange={(e) => setQ(e.target.value)} />
        <span className="library-archived"><Toggle checked={archived} onCheckedChange={setArchived} label="Show archived artifacts" testid="library-archived" />Archived</span>
        <Button onClick={() => file.current?.click()} data-testid="library-add"><Icon name="plus" />Add file</Button>
        <input ref={file} type="file" hidden onChange={(e) => { add(e.target.files?.[0]); e.target.value = ""; }} data-testid="library-file" />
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
        <div className="artifact-grid">{pinned.map(card)}</div>
      </section>}
      {rest.length > 0 && <section className="library-section">
        {pinned.length > 0 && <h3 className="library-section-head">Everything else</h3>}
        <div className="artifact-grid">{rest.map(card)}</div>
      </section>}
      {mine.length > 0 && !shown.length && <p className="library-note faint">Nothing matches.</p>}
    </div>
  );
}
