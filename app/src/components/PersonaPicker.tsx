// Pick the persona a Project reads with: its own pack, or the global default.
import { useEffect, useState } from "react";
import { api, NotAvailable, PersonaList } from "../api";
import { errText } from "../util";
import { Select } from "../ui";
import { personaChanged, useProjectPersona } from "../persona";
import { signinEpochNow } from "../store";

const DEFAULT = "";

export function PersonaPicker({ projectId }: { projectId: string }) {
  const current = useProjectPersona(projectId);
  const [list, setList] = useState<PersonaList | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    api.personas().then(setList).catch((e) => { if (!(e instanceof NotAvailable)) setErr(errText(e)); });
  }, []);

  // Older daemons have no personas: show nothing.
  if (!list || !current) return err ? <span className="bad small-text">{err}</span> : null;

  const defaultName = list.packs.find((p) => p.id === list.default)?.name ?? list.default;
  const pick = async (value: string) => {
    setBusy(true); setErr(null);
    const epoch = signinEpochNow();
    try { personaChanged(await api.setProjectPersona(projectId, value === DEFAULT ? null : value), epoch); }
    catch (e) { setErr(errText(e)); }
    finally { setBusy(false); }
  };

  return (
    <span className="persona-picker flex items-center gap-2" title={current.fallback ?? "Role names and labels this Project uses"}>
      {err && <span className="font-sans text-s text-red" role="alert">{err}</span>}
      <Select value={current.project_override ?? DEFAULT} disabled={busy} testid="persona-picker" aria-label="Persona"
        className="w-48 min-w-0" onValueChange={(v) => void pick(v)}>
        <option value={DEFAULT}>Default ({defaultName})</option>
        {list.packs.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
      </Select>
    </span>
  );
}
