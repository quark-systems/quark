// The coordinator's inbox, on the Agents tab's Activity panel: what is waiting for it to read (notes,
// inbound messages, trigger notes) and a box to leave it a note it reads when it next looks.
import React, { useEffect, useState } from "react";
import { api, InboxMessage, NotAvailable } from "../api";
import { useDraft } from "../drafts";
import { useStore } from "../store";
import { errText } from "../util";
import { Button, FormError, SectionLabel, TextArea } from "../ui";

export function CoordinatorInbox({ project: pid }: { project: string }) {
  const connected = useStore((s) => s.connected);
  const [inbox, setInbox] = useState<InboxMessage[] | null>(null);
  const [text, setText] = useDraft(`inbox-note:${pid}`);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [sent, setSent] = useState(false);
  const load = () => api.projectAutomation(pid).then((a) => setInbox(a.inbox))
    .catch((e) => { if (!(e instanceof NotAvailable)) setErr(errText(e)); });
  useEffect(() => { void load(); }, [pid, connected]);

  const send = async () => {
    setBusy(true); setErr(null); setSent(false);
    try { await api.postInboxNote(pid, text.trim()); setText(""); setSent(true); await load(); }
    catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  if (!inbox) return err ? <section><FormError>{err}</FormError></section> : null;
  return (
    <section className="flex flex-col gap-2" data-testid="automation-inbox" aria-label="Coordinator inbox">
      <SectionLabel>Coordinator inbox</SectionLabel>
      {inbox.length ? (
        <ul className="m-0 flex list-none flex-col gap-1.5 p-0">{inbox.map((m) => (
          <li key={m.channel + m.id} data-testid="automation-inbox-item" className="flex flex-col gap-0.5 font-sans text-s">
            <span className="text-fg">{m.body}</span>
            <span className="font-mono text-xs text-dim">{m.channel} · {m.from} · {new Date(m.at).toLocaleString()}</span>
          </li>))}
        </ul>
      ) : <p className="m-0 font-sans text-s text-dim">Nothing waiting for the coordinator.</p>}
      <TextArea aria-label="Note for the coordinator" placeholder="A note the coordinator reads when it next looks" rows={2} value={text}
        onChange={(e) => { setText(e.target.value); setSent(false); }} />
      <div className="flex items-center gap-2.5">
        <Button disabled={busy || !text.trim()} onClick={() => void send()}>Leave note</Button>
        {sent && <span className="font-sans text-s text-dim" data-testid="automation-note-sent">Left for the coordinator.</span>}
      </div>
      {err && <FormError>{err}</FormError>}
    </section>
  );
}
