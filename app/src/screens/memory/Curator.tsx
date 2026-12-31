// The memory curator: what it proposes, one group for each kind of change, the charter every agent
// reads first, and how it runs. It changes nothing until a group or a proposal is accepted here.
import React, { useState } from "react";
import { api, BeadsMemory, CurationAction, CurationItem, MemoryCurator } from "../../api";
import { curationGroups } from "../../memory";
import { ago, errText } from "../../util";
import { BeadMarkdown, Button, EmptyState, FormError, Spinner, TextArea, Toggle } from "../../ui";

const WORDS: Record<CurationAction, { title: (n: number) => string; does: string }> = {
  charter: { title: () => "Write the charter", does: "Every agent reads it before anything else." },
  supersede: { title: (n) => `Replace ${n} older ${memories(n)}`, does: "The older one goes to the archive." },
  merge: { title: (n) => `Merge ${n} ${n === 1 ? "group" : "groups"} that say the same`, does: "One memory stays, with the text below. The others go to the archive." },
  expire: { title: (n) => `Retire ${n} no longer true`, does: "They go to the archive." },
  graduate: { title: (n) => `Move ${n} ${memories(n)} to the docs`, does: "The coordinator is asked for a pull request. The memory stays until that is merged." },
  verify: { title: (n) => `Confirm ${n} still true`, does: "The curator checked them. They count as fresh again." },
};
function memories(n: number) { return n === 1 ? "memory" : "memories"; }
const MAX_CHARTER = 8 * 1024;
const bytes = (s: string) => new TextEncoder().encode(s.trim()).length;

export function Curator({ pid, curator, memories, onChange }: {
  pid: string; curator: MemoryCurator; memories: BeadsMemory[]; onChange: (c: MemoryCurator) => void;
}) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const act = async (call: () => Promise<MemoryCurator>) => {
    if (busy) return false;
    setBusy(true); setErr(null);
    try { onChange(await call()); return true; }
    catch (e) {
      setErr(errText(e));
      // Some of a group may be decided already.
      api.memoryCurator(pid).then(onChange).catch(() => undefined);
      return false;
    } finally { setBusy(false); }
  };
  const decide = (accept: boolean, items: CurationItem[]) =>
    void act(() => api.decideCuration(pid, { [accept ? "accept" : "decline"]: items.map((i) => i.id) }));
  const text = new Map(memories.map((m) => [m.key, m.value]));
  const groups = curationGroups(curator.items);
  const decided = curator.items.filter((i) => i.state === "accepted" || i.state === "declined");

  return (
    <div className="mem-curator" data-testid="memory-curator">
      <section className="mem-card agent">
        <div className="mem-card-head">
          <b className="violet">Memory curator</b>
          <span className="faint small-text">{curator.running ? <><Spinner /> looking through the memory…</> : curator.last_run ? `last ran ${ago(curator.last_run)}` : "has not run yet"}</span>
          <span className="spacer" />
          <Button onClick={() => void act(() => api.runMemoryCurator(pid))} disabled={busy || curator.running} data-testid="curator-run">Run now</Button>
        </div>
        <p>{curator.last_note ?? "It reads this project's memory at night and proposes what to merge, replace, retire or move to the docs. Nothing changes until you accept it."}</p>
        <div className="mem-setting"><Toggle label="Run at night" checked={curator.enabled} disabled={busy} onCheckedChange={(enabled) => void act(() => api.updateMemoryCurator(pid, { enabled }))} />
          <span>Run at night <span className="faint">· at 3 AM, when the memory changed or a week has passed</span></span></div>
        <div className="mem-setting"><Toggle label="Archive without asking" checked={curator.auto_archive} disabled={busy} onCheckedChange={(auto_archive) => void act(() => api.updateMemoryCurator(pid, { auto_archive }))} />
          <span>Archive without asking <span className="faint">· replaced and expired memories only; you can restore each one</span></span></div>
        {err && <FormError>{err}</FormError>}
      </section>

      {!groups.length && !curator.running && <EmptyState title="Nothing to decide">What the curator proposes waits here for you.</EmptyState>}
      {groups.map((g) => (
        <section className="mem-card" key={g.action} data-testid={`curation-${g.action}`}>
          <div className="mem-card-head">
            <b>{WORDS[g.action].title(g.items.length)}</b>
            <span className="spacer" />
            {g.items.length > 1 && <Button kind="quiet" disabled={busy} onClick={() => decide(false, g.items)}>Decline all</Button>}
            {g.items.length > 1 && <Button disabled={busy} onClick={() => decide(true, g.items)}>Accept all {g.items.length}</Button>}
          </div>
          <p className="faint small-text">{WORDS[g.action].does}</p>
          {g.items.map((i) => (
            <div className="mem-change" key={i.id} data-testid="curation-item">
              {i.keys.map((k) => <Said key={k} k={k} text={text.get(k)} gone={g.action === "supersede" || g.action === "merge" || g.action === "expire"} />)}
              {i.keep && <><div className="faint small-text">{g.action === "merge" ? "becomes" : "replaced by"}</div><Said k={i.keep} text={i.text ?? text.get(i.keep)} /></>}
              {g.action === "charter" ? (
                <ProposedCharter pid={pid} item={i} busy={busy} act={act} decide={(accept) => decide(accept, [i])} />
              ) : (
                <div className="mem-change-foot">
                  <span className="small-text violet">{i.why}</span>
                  <span className="spacer" />
                  <Button kind="quiet" disabled={busy} onClick={() => decide(false, [i])}>Decline</Button>
                  <Button disabled={busy} onClick={() => decide(true, [i])}>Accept</Button>
                </div>
              )}
            </div>
          ))}
        </section>
      ))}

      <Charter key={curator.charter?.updated_at ?? "none"} pid={pid} charter={curator.charter} busy={busy} save={(t) => act(() => api.writeMemoryCharter(pid, t))} />

      {decided.length > 0 && (
        <section className="mem-card">
          <div className="mem-card-head"><b>Decided lately</b></div>
          {decided.map((i) => (
            <div className="mem-decided small-text" key={i.id}>
              <span>{i.state === "accepted" ? "Accepted" : "Declined"}</span>
              <span className="ellipsis" title={i.why}>{i.action === "charter" ? "the charter" : i.keys.join(", ")}</span>
              <span className="faint">{i.decided_by ? `${i.decided_by} · ` : ""}{ago(i.decided_at)}</span>
            </div>
          ))}
        </section>
      )}
    </div>
  );
}

function Said({ k, text, gone }: { k: string; text?: string; gone?: boolean }) {
  return (
    <div className={"mem-said" + (gone ? " gone" : "")}>
      <span className="mono faint small-text">{k}</span>
      <span>{text ?? "This memory is gone since."}</span>
    </div>
  );
}

/** A charter the curator proposes: accept it as it is, edit it first, or say what an agent should change. */
function ProposedCharter({ pid, item, busy, act, decide }: {
  pid: string; item: CurationItem; busy: boolean;
  act: (call: () => Promise<MemoryCurator>) => Promise<boolean>; decide: (accept: boolean) => void;
}) {
  const [mode, setMode] = useState<"read" | "edit" | "ask">("read");
  const [text, setText] = useState("");
  const [note, setNote] = useState("");
  const was = item.text ?? "", changed = text.trim() !== was;
  const close = (ok: boolean) => { if (ok) setMode("read"); return ok; };
  const save = () => changed ? act(() => api.editCuration(pid, item.id, text)) : Promise.resolve(true);
  const bad = busy || !text.trim() || bytes(text) > MAX_CHARTER;
  if (mode === "edit") return (
    <form onSubmit={(e) => { e.preventDefault(); if (!bad) void save().then(close).then((ok) => { if (ok) decide(true); }); }}>
      <TextArea aria-label="Proposed charter" autoFocus rows={10} value={text} onChange={(e) => setText(e.target.value)} />
      <div className="mem-change-foot">
        <CharterSize text={text} />
        <span className="spacer" />
        <Button kind="quiet" onClick={() => setMode("read")}>Cancel</Button>
        <Button disabled={bad} onClick={() => void save().then(close)}>Save</Button>
        <Button kind="primary" type="submit" disabled={bad}>Save and accept</Button>
      </div>
    </form>
  );
  return (
    <>
      <BeadMarkdown className="mem-charter" text={was} project={pid} />
      {item.revise_error && !item.revising && <FormError>{item.revise_error}</FormError>}
      {mode === "ask" && !item.revising ? (
        <form onSubmit={(e) => {
          e.preventDefault();
          if (!busy && note.trim()) void act(() => api.reviseCuration(pid, item.id, note)).then(close);
        }}>
          <TextArea aria-label="What to change" autoFocus rows={3} value={note} placeholder="What should the agent change?" onChange={(e) => setNote(e.target.value)} />
          <div className="mem-change-foot">
            <span className="small-text faint">It writes a new version for you to decide on.</span>
            <span className="spacer" />
            <Button kind="quiet" onClick={() => setMode("read")}>Cancel</Button>
            <Button kind="primary" type="submit" disabled={busy || !note.trim()}>Ask agent</Button>
          </div>
        </form>
      ) : (
        <div className="mem-change-foot">
          <span className="small-text violet">{item.revising ? <><Spinner /> An agent is revising it…</> : <>{item.why}{item.edited_by && !item.revise_error && <span className="faint"> · changed since it was proposed</span>}</>}</span>
          <span className="spacer" />
          <Button kind="quiet" disabled={busy} onClick={() => decide(false)}>Decline</Button>
          {item.revising !== undefined && <>
            <Button kind="quiet" disabled={busy || item.revising} onClick={() => { if (!item.revise_error) setNote(""); setMode("ask"); }}>Ask for changes</Button>
            <Button kind="quiet" disabled={busy || item.revising} onClick={() => { setText(was); setMode("edit"); }}>Edit</Button>
          </>}
          <Button disabled={busy || item.revising} onClick={() => decide(true)}>Accept</Button>
        </div>
      )}
    </>
  );
}

function CharterSize({ text }: { text: string }) {
  const size = bytes(text), over = size > MAX_CHARTER;
  return <span className={"small-text " + (over ? "bad" : "faint")}>{(size / 1024).toFixed(1)} of 8 KB{over && ". Every agent reads all of it, so shorten it."}</span>;
}

function Charter({ pid, charter, busy, save }: {
  pid: string; charter: MemoryCurator["charter"]; busy: boolean; save: (text: string) => Promise<boolean>;
}) {
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState(charter?.text ?? "");
  const over = bytes(text) > MAX_CHARTER;
  return (
    <section className="mem-card" data-testid="memory-charter">
      <div className="mem-card-head">
        <b>Charter</b>
        <span className="faint small-text">{charter ? `${charter.updated_by} · ${ago(charter.updated_at)}` : "none yet"}</span>
        <span className="spacer" />
        {!editing && <Button onClick={() => setEditing(true)}>{charter ? "Edit" : "Write one"}</Button>}
      </div>
      {editing ? (
        <form onSubmit={(e) => { e.preventDefault(); if (!over) void save(text).then((ok) => { if (ok) setEditing(false); }); }}>
          <TextArea aria-label="Charter" rows={10} value={text} onChange={(e) => setText(e.target.value)} />
          <div className="mem-change-foot">
            <CharterSize text={text} />
            <span className="spacer" />
            <Button kind="quiet" onClick={() => { setText(charter?.text ?? ""); setEditing(false); }}>Cancel</Button>
            <Button kind="primary" type="submit" disabled={busy || over}>{text.trim() || !charter ? "Save charter" : "Remove charter"}</Button>
          </div>
        </form>
      ) : charter ? <BeadMarkdown className="mem-charter" text={charter.text} project={pid} />
        : <p className="faint small-text">The few rules and facts every coordinator and worker is told first. Write it yourself, or accept one the curator proposes.</p>}
    </section>
  );
}
