// Harness defaults: the model and effort each harness's workers start with when nothing names one.
// A dispatch rule's candidate, the coordinator's pick and a relaunch all win; these fill only what
// they leave out, so a worker never starts on a model Quark cannot name.
import React, { useEffect, useMemo, useState } from "react";
import { api, HarnessDefault, HarnessInfo, NotAvailable } from "../api";
import { HarnessLogo } from "../components/WorkerCard";
import { Unavailable } from "../components/Unavailable";
import { errText } from "../util";

type Row = { model: string; effort: string };
const rowsOf = (list: HarnessDefault[]): Record<string, Row> =>
  Object.fromEntries(list.map((d) => [d.harness, { model: d.model ?? "", effort: d.effort ?? "" }]));
const listOf = (rows: Record<string, Row>): HarnessDefault[] =>
  Object.entries(rows)
    .map(([harness, r]) => ({ harness, model: r.model.trim() || null, effort: r.effort || null }))
    .filter((d) => d.model || d.effort)
    .sort((a, b) => a.harness.localeCompare(b.harness));
const same = (a: Record<string, Row>, b: Record<string, Row>) => JSON.stringify(listOf(a)) === JSON.stringify(listOf(b));

export function HarnessDefaults({ harnesses }: { harnesses: HarnessInfo[] }) {
  const [saved, setSaved] = useState<Record<string, Row> | null>(null);
  const [rows, setRows] = useState<Record<string, Row>>({});
  const [unavailable, setUnavailable] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const loaded = (list: HarnessDefault[]) => { const r = rowsOf(list); setSaved(r); setRows(r); setErr(null); };
  useEffect(() => {
    api.harnessDefaults().then((d) => loaded(d.defaults))
      .catch((e) => { if (e instanceof NotAvailable) setUnavailable(true); else setErr(errText(e)); });
  }, []);

  // Workers' harnesses, installed first; a saved default for one not listed still shows.
  const list = useMemo(() => {
    const workers = harnesses.filter((h) => h.roles.includes("worker"));
    const extra = Object.keys(saved ?? {}).filter((id) => !workers.some((h) => h.id === id));
    return [
      ...workers.filter((h) => h.install.installed),
      ...workers.filter((h) => !h.install.installed),
    ].map((h): { id: string; h?: HarnessInfo } => ({ id: h.id, h })).concat(extra.map((id) => ({ id })));
  }, [harnesses, saved]);

  if (unavailable) return <div className="dx-wide"><Unavailable what="Harness defaults" endpoint="GET /v1/harness-defaults" /></div>;
  if (!saved) return <div className="dx-wide empty">{err ? <span className="bad">{err}</span> : "Loading…"}</div>;

  const dirty = !same(rows, saved);
  const set = (id: string, r: Partial<Row>) => setRows((all) => ({ ...all, [id]: { ...(all[id] ?? { model: "", effort: "" }), ...r } }));
  const save = async () => {
    setBusy(true);
    try { loaded((await api.saveHarnessDefaults(listOf(rows))).defaults); }
    catch (e) { setErr(errText(e)); }
    finally { setBusy(false); }
  };
  return (
    <div className="dx-wide">
      <form className="form dx-form" data-testid="harness-defaults" onSubmit={(e) => { e.preventDefault(); void save(); }}>
        <div className="hint-line">
          The model and effort each harness's workers start with when nothing names one. A dispatch rule's candidate, the
          coordinator's pick and a relaunch all win. Left blank, the harness starts on its own default model, and the worker
          shows "harness default" until the harness says which model it is.
        </div>
        <div className="hd-grid">
          {list.map(({ id, h }) => {
            const r = rows[id] ?? { model: "", effort: "" };
            const name = h?.name ?? id;
            return (
              <div className="dx-cand-row hd-row" key={id} data-testid="harness-default">
                <span className="hd-name"><HarnessLogo harness={id} size={14} /> {name}{h && !h.install.installed && <span className="faint"> (not installed)</span>}</span>
                {h?.models.selection === "automatic" ? <span className="faint small-text dx-auto">picks its own model</span> : (
                  <input value={r.model} aria-label={`${name} default model`} onChange={(e) => set(id, { model: e.target.value })}
                    placeholder={h?.models.selection === "provider_qualified" ? "provider/model" : "Harness default"} />
                )}
                <select value={r.effort} aria-label={`${name} default effort`} disabled={(h?.efforts.length ?? 0) === 0 && !r.effort}
                  onChange={(e) => set(id, { effort: e.target.value })}>
                  <option value="">Harness default</option>
                  {[...new Set([...(h?.efforts ?? []), ...(r.effort ? [r.effort] : [])])].map((x) => <option key={x} value={x}>{x}</option>)}
                </select>
              </div>
            );
          })}
        </div>
        {err && <div className="form-error" role="alert">{err}</div>}
        <div className="form-actions">
          {dirty && <button className="link" type="button" onClick={() => { setRows(saved); setErr(null); }}>Revert</button>}
          <button className="btn on" type="submit" disabled={!dirty || busy} data-testid="harness-defaults-save">{busy ? "Saving…" : "Save"}</button>
        </div>
      </form>
    </div>
  );
}
