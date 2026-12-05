// An artifact's review tools: Compare (two versions through the diff view) and Edit (a person's
// change to a text artifact, saved as a new version on the one it started from).
import React, { useEffect, useMemo, useState } from "react";
import { api, ApiError, type Artifact, type ArtifactVersion } from "../../api";
import { putArtifact } from "../../store";
import { errText } from "../../util";
import { unifiedDiff } from "../../artifacts";
import { parseUnifiedDiff } from "../diff/model";
import { DiffView } from "../diff/DiffView";
import { Button, Select, TextArea, TextInput } from "../../ui";

/** The text of each version asked for, by number; null while loading. */
function useVersionTexts(a: Artifact, ns: number[]): { texts: Record<number, string> | null; error: string | null } {
  const [state, setState] = useState<{ texts: Record<number, string> | null; error: string | null }>({ texts: null, error: null });
  const key = ns.join(",");
  useEffect(() => {
    let live = true;
    setState({ texts: null, error: null });
    Promise.all(ns.map((n) => api.artifactContent(a.project_id, a.id, n).then((b) => b.text())))
      .then((t) => { if (live) setState({ texts: Object.fromEntries(ns.map((n, i) => [n, t[i]])), error: null }); },
        (e) => { if (live) setState({ texts: null, error: errText(e) }); });
    return () => { live = false; };
  }, [a.project_id, a.id, key]); // eslint-disable-line react-hooks/exhaustive-deps
  return state;
}

/** Version `n` against an earlier one (the one before it, unless you pick another). */
export function ArtifactCompare({ artifact: a, versions, n }: { artifact: Artifact; versions: ArtifactVersion[]; n: number }) {
  const earlier = versions.filter((v) => v.n < n);
  const [from, setFrom] = useState<number>(earlier[0]?.n ?? n);
  useEffect(() => { setFrom(versions.filter((v) => v.n < n)[0]?.n ?? n); }, [n]); // eslint-disable-line react-hooks/exhaustive-deps
  const { texts, error } = useVersionTexts(a, [from, n]);
  const pathOf = (k: number) => versions.find((v) => v.n === k)?.path ?? `library/${a.slug}/${a.file_name}`;
  const files = useMemo(() => (texts ? parseUnifiedDiff(unifiedDiff(texts[from] ?? "", texts[n] ?? "", pathOf(from), pathOf(n))) : []),
    [texts, from, n]); // eslint-disable-line react-hooks/exhaustive-deps

  if (!earlier.length) return <div className="empty">Version {n} is the first; there is nothing earlier to compare it with.</div>;
  return (
    <div className="artifact-compare" data-testid="artifact-compare">
      <div className="artifact-compare-bar">
        <span>Changes in v{n} since</span>
        <Select aria-label="Compare with" value={String(from)} onValueChange={(v) => setFrom(Number(v))}>
          {earlier.map((v) => <option key={v.n} value={String(v.n)}>{`v${v.n}${v.note ? `: ${v.note}` : ""}`}</option>)}
        </Select>
      </div>
      {error ? <div className="empty">{error}</div>
        : !texts ? <div className="empty">Loading…</div>
        : files.length && files[0].lines.length ? <DiffView files={files} />
        : <div className="empty" data-testid="artifact-compare-same">No changes between v{from} and v{n}.</div>}
    </div>
  );
}

/** Edit a text artifact. Saving adds a version on the one you started from; if someone published
 *  since, the save is refused and your text stays here until you save over theirs or discard it. */
export function ArtifactEditor({ artifact: a, onDone }: { artifact: Artifact; onDone: () => void }) {
  const [startedAt] = useState(a.current_version);
  const [base, setBase] = useState(a.current_version);
  const { texts, error: loadError } = useVersionTexts(a, [startedAt]);
  const [text, setText] = useState<string | null>(null);
  const [note, setNote] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [stale, setStale] = useState(false);
  const [saving, setSaving] = useState(false);
  useEffect(() => { if (texts && text === null) setText(texts[startedAt] ?? ""); }, [texts]); // eslint-disable-line react-hooks/exhaustive-deps

  const save = (on: number) => {
    if (text === null) return;
    setSaving(true); setError(null);
    api.addArtifactVersion(a.project_id, a.id, new Blob([text], { type: a.mime || "text/plain" }), { name: a.file_name, base: on, note: note.trim() || undefined })
      .then((r) => { putArtifact(r.artifact); onDone(); }, (e) => {
        setSaving(false);
        if (e instanceof ApiError && e.status === 409) { setStale(true); return; }
        setError(errText(e));
      });
  };

  if (loadError) return <div className="empty">{loadError}</div>;
  if (text === null) return <div className="empty">Loading…</div>;
  return (
    <div className="artifact-editor" data-testid="artifact-editor">
      {stale && (
        <div className="artifact-view-old" role="alert" data-testid="artifact-stale">
          <span>Version {a.current_version} was published while you edited v{base}. Your text is still here.</span>
          <Button onClick={() => { setBase(a.current_version); setStale(false); save(a.current_version); }} disabled={saving} data-testid="artifact-save-over">Save over it</Button>
        </div>
      )}
      {error && <div className="artifact-view-error" role="alert">{error}</div>}
      <TextArea className="artifact-editor-text" aria-label={`Edit ${a.title}`} value={text} onChange={(e) => setText(e.target.value)} spellCheck={false} />
      <div className="artifact-editor-bar">
        <TextInput aria-label="What changed (optional)" placeholder="What changed (optional)" value={note} onChange={(e) => setNote(e.target.value)} />
        <span className="spacer" />
        <Button kind="quiet" onClick={onDone} disabled={saving}>Discard</Button>
        <Button kind="primary" onClick={() => save(base)} disabled={saving || stale} data-testid="artifact-save">Save as v{a.current_version + 1}</Button>
      </div>
    </div>
  );
}
