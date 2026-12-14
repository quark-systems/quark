// Console: Settings. The org itself (its name, its slug, its owners, deleting it) and its own
// rules: how people sign in, and how long a session lasts. Tools (agents, GitHub, issue trackers,
// clouds) have a page of their own.
import React, { useEffect, useState } from "react";
import { api, type CloudOrg, type OrgMember } from "./api";
import { Button } from "./parts";

export function Section({ title, sub, children }: { title: string; sub: string; children: React.ReactNode }) {
  return (
    <section className="c-card" aria-label={title} style={{ maxWidth: 820 }}>
      <div><h2 className="heading">{title}</h2><p className="small ink-3">{sub}</p></div>
      {children}
    </section>
  );
}

/** What a slug may be: 2 to 39 lower case letters, digits and single dashes. */
export function slugOk(s: string): boolean {
  return /^[a-z0-9]+(-[a-z0-9]+)*$/.test(s) && s.length >= 2 && s.length <= 39;
}

export function Settings({ org, tools, changed, runtimes }: {
  org: CloudOrg;
  /** The org's runtimes, with system health. */
  runtimes?: React.ReactNode;
  tools: { href: string; onClick: (e: React.MouseEvent) => void };
  /** The org was renamed or deleted: read the person's orgs again. */
  changed: (deleted: boolean) => void;
}) {
  const [name, setName] = useState(org.name);
  const [slug, setSlug] = useState(org.slug ?? "");
  const [members, setMembers] = useState<OrgMember[]>([]);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const owner = !!org.owner;
  useEffect(() => { api.members(org.id).then(setMembers).catch(() => {}); }, [org.id]);
  const owners = members.filter((m) => m.owner);
  const dirty = name.trim() !== org.name || slug !== (org.slug ?? "");

  const act = async (f: () => Promise<unknown>, done: string | null, deleted = false) => {
    setBusy(true); setErr(null); setNote(null);
    try { await f(); setNote(done); changed(deleted); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); } finally { setBusy(false); }
  };
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    const change: { name?: string; slug?: string } = {};
    if (name.trim() !== org.name) change.name = name.trim();
    if (slug !== (org.slug ?? "")) change.slug = slug;
    void act(() => api.updateOrg(org.id, change), "Saved.");
  };
  const remove = () => {
    const typed = window.prompt(`Delete ${org.name} for everyone in it? Its people lose access, and its invitations, GitHub link and tool settings are deleted. This can't be undone.\n\nType the org's name to delete it.`);
    if (typed === null) return;
    if (typed.trim() !== org.name) { setErr("The name didn't match, so nothing was deleted."); return; }
    void act(() => api.deleteOrg(org.id), null, true);
  };

  return (
    <>
      <header className="c-head"><h1 className="title">Settings</h1><span className="ink-3">{org.name}</span></header>
      <p className="ink-3" style={{ maxWidth: 820 }}>Agents, GitHub and the org's other tools are on <a {...tools}>Tools</a>.</p>
      {err && <div className="c-error" role="alert">{err}</div>}
      {note && <div className="c-note" role="status">{note}</div>}
      <Section title="General" sub={owner ? "The org's name, and the name in its links." : "Only an owner changes these."}>
        <form className="c-form" onSubmit={save} data-testid="org-general">
          <label className="c-row"><span className="ink-3" style={{ width: 160 }}>Name</span>
            <input className="c-field" style={{ width: 320 }} value={name} disabled={!owner || busy} maxLength={100}
              onChange={(e) => setName(e.target.value)} aria-label="Org name" /></label>
          <label className="c-row"><span className="ink-3" style={{ width: 160 }}>Slug</span>
            <input className="c-field" style={{ width: 320 }} value={slug} disabled={!owner || busy} maxLength={39}
              onChange={(e) => setSlug(e.target.value.toLowerCase())} aria-label="Org slug" aria-invalid={!!slug && !slugOk(slug)} /></label>
          {owner && slug && !slugOk(slug) && <span className="small ink-3">2 to 39 lower case letters, digits and single dashes.</span>}
          {owner && <div className="c-row"><Button variant="primary" type="submit" disabled={busy || !dirty || !name.trim() || !slugOk(slug)}>Save</Button></div>}
        </form>
      </Section>
      <Section title="Owners" sub="Owners are admins who also name the org, make other owners and delete it. An org always keeps one. Change who owns it on People.">
        <div className="c-row ink-2" data-testid="owners">{owners.length ? owners.map((m) => m.user.login ? `${m.user.name} (@${m.user.login})` : m.user.name).join(", ") : "Loading…"}</div>
      </Section>
      {runtimes && (
        <Section title="Runtimes" sub="Where the org's projects run: one for each person, holding all their projects, only theirs to open. Each sleeps when idle and wakes on its next use.">
          {runtimes}
        </Section>
      )}
      <Section title="Sign-in" sub="How people sign in and how long a session lasts.">
        <div className="c-row"><span className="ink-3" style={{ width: 160 }}>Identity provider</span><span className="ink-2">GitHub</span></div>
        <div className="c-row"><span className="ink-3" style={{ width: 160 }}>Session</span><span className="ink-2">30 days unused; access changes reach every project within 15 minutes</span></div>
      </Section>
      {owner && (
        <Section title="Delete this org" sub="Delete its runtimes first, under Runtimes. Then the org, its people's access, invitations, GitHub link and tool settings go with it.">
          <div className="c-row"><Button variant="danger" disabled={busy} onClick={remove} data-testid="delete-org">Delete {org.name}</Button></div>
        </Section>
      )}
    </>
  );
}
