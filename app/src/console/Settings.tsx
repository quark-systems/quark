// Console: Org settings (admins and owners). The org itself: its name and short name, who owns
// it, how people sign in and join, and deleting it. Only owners change the name or delete the org;
// admins read the page. Agents, connections and usage have pages of their own.
import React, { useCallback, useEffect, useRef, useState } from "react";
import { Badge, Banner, Button, ButtonLink, CopyField, Dialog, Field, PersonMark, QuarkLoader, TextInput, useToast } from "../ui";
import { api, ApiError, type CloudCluster, type CloudOrg, type OrgInvitation, type OrgMember, type OrgProject } from "./api";
import { deleteOutcome } from "./model";
import { GitHubMark } from "./Connections";
import { PageHead, SectionHead } from "./kit";
import { TelemetryPolicy } from "./Telemetry";

/** What a short name may be: 2 to 39 lower case letters, digits and single dashes. */
/** Why a short name was refused, with the free one Quark Cloud suggests when it is taken. */
export function slugRefusal(e: unknown): string {
  if (e instanceof ApiError && e.code === "slug_taken") {
    const free = typeof e.more.suggestion === "string" ? e.more.suggestion : null;
    return `Another org uses that short name.${free ? ` ${free} is free.` : ""}`;
  }
  return e instanceof Error ? e.message : String(e);
}

export function slugOk(s: string): boolean {
  return /^[a-z0-9]+(-[a-z0-9]+)*$/.test(s) && s.length >= 2 && s.length <= 39;
}

/** "7 projects", "1 runtime": a count with its noun. */
export function count(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

type Link = { href: string; onClick: (e: React.MouseEvent) => void };
const box = "rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line";

function Row({ title, children, action, mark, testid }: { title: React.ReactNode; children: React.ReactNode; action?: React.ReactNode; mark?: React.ReactNode; testid?: string }) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3" data-testid={testid}>
      {mark && <span className="grid size-7 flex-none place-items-center">{mark}</span>}
      <div className="flex min-w-[220px] flex-1 flex-col gap-0.5">
        <span className="font-semibold">{title}</span>
        <span className="text-s text-dim wrap-anywhere">{children}</span>
      </div>
      {action && <div className="ml-auto flex flex-none flex-wrap items-center gap-2">{action}</div>}
    </div>
  );
}

export function Settings({ org, changed, people }: {
  org: CloudOrg;
  /** The org was renamed or deleted: read the person's orgs again. */
  changed: (deleted: boolean) => void;
  people: Link;
}) {
  const toast = useToast();
  const owner = !!org.owner;
  const [name, setName] = useState(org.name);
  const [data, setData] = useState<{ members: OrgMember[]; invitations: OrgInvitation[]; projects: OrgProject[]; runtimes: CloudCluster[] } | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const [slug, setSlug] = useState(org.slug ?? "");
  const [slugErr, setSlugErr] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  // A deletion is known to be going on: from a 502 on the delete dialog, or
  // from a successful load that saw `org_deleting`. It drives the banner and
  // the polling, so a failed refresh can't make the wait look finished.
  const [deletingKnown, setDeletingKnown] = useState(false);
  const fail = (e: unknown) => setErr(e instanceof Error ? e.message : String(e));

  const changedRef = useRef(changed);
  changedRef.current = changed;
  const goneRef = useRef(false);
  // A generation, not a flag: StrictMode's first cleanup is not a real
  // unmount, so only an answer from the current generation may act.
  const genRef = useRef(0);
  useEffect(() => { genRef.current += 1; return () => { genRef.current += 1; }; }, []);
  const knownRef = useRef(false);
  const setKnown = (v: boolean) => { knownRef.current = v; setDeletingKnown(v); };
  /** The org is gone only when a successful `api.me()` no longer lists it: a
   *  failed or refused answer (offline, 401, 403, 5xx, a 404 alone) says nothing. */
  const orgGone = async (): Promise<boolean> => {
    try { return !(await api.me()).orgs.some((o) => o.id === org.id); } catch { return false; }
  };
  const markGone = () => {
    if (goneRef.current) return;
    goneRef.current = true;
    toast(`${org.name} is deleted`);
    changedRef.current(true);
  };
  const load = useCallback(async (background = false) => {
    const gen = genRef.current;
    const alive = () => gen === genRef.current;
    try {
      const quiet = <T,>(p: Promise<T>, d: T) => p.catch(() => d);
      // A background refresh takes no defaults: a failed request must not
      // masquerade as an empty list and end the wait or bring Delete back.
      const [members, invitations, projects, runtimes] = await Promise.all([
        api.members(org.id),
        background ? api.invitations(org.id) : quiet(api.invitations(org.id), []),
        background ? api.projects(org.id) : quiet(api.projects(org.id), []),
        background ? api.clusters(org.id) : quiet(api.clusters(org.id), []),
      ]);
      if (!alive()) return;
      if (runtimes.some((r) => r.org_deleting)) setKnown(true);
      // No runtime is marked being deleted: only `api.me()` decides whether
      // the org itself is gone, or merely its last runtime. An empty list is
      // not finished yet: Quark Cloud may have marked the last runtime
      // deleted and still be removing the org, so keep waiting for it.
      if (background && !runtimes.some((r) => r.org_deleting)) {
        if (await orgGone()) { if (alive()) markGone(); return; }
        if (!alive()) return;
        if (runtimes.length > 0) setKnown(false);
      }
      setData({ members, invitations, projects, runtimes });
      if (!background) setErr(null);
    } catch (e) {
      // "Gone" is decided only while a deletion is known to be going on;
      // without one, a failed load shows the error as before.
      if (!alive()) return;
      if (background && knownRef.current && (await orgGone())) { if (alive()) markGone(); return; }
      // A failed background refresh keeps what is on the page, as it was.
      if (!background) fail(e);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [org.id, org.name, toast]);
  useEffect(() => { void load(); }, [load]);
  // While an org is being deleted, look again every 30 seconds, as Usage
  // does, so the page follows Quark Cloud's own work to the end. Hidden
  // pages ask nothing, and look once when they come back.
  useEffect(() => {
    if (!deletingKnown && !data?.runtimes.some((r) => r.org_deleting)) return;
    const tick = () => { if (document.visibilityState !== "hidden") void load(true); };
    const onVisible = () => { if (document.visibilityState === "visible") tick(); };
    const t = setInterval(tick, 30_000);
    document.addEventListener("visibilitychange", onVisible);
    return () => { clearInterval(t); document.removeEventListener("visibilitychange", onVisible); };
  }, [data, deletingKnown, load]);
  useEffect(() => { setName(org.name); }, [org.name]);

  if (!data) {
    return err ? <Banner tone="danger" title="Org settings didn't load." action={<Button onClick={() => void load()}>Try again</Button>}>{err}</Banner>
      : <div className="grid flex-1 place-items-center"><QuarkLoader compact title="Loading org settings" /></div>;
  }

  const owners = data.members.filter((m) => m.owner);
  const dirty = name.trim() !== org.name && name.trim().length > 0;
  const saveName = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!dirty) return;
    setSaving(true);
    try { await api.updateOrg(org.id, { name: name.trim() }); changed(false); setErr(null); toast("Org name saved"); } catch (e2) { fail(e2); } finally { setSaving(false); }
  };
  const runtimes = data.runtimes.length;
  const beingDeleted = deletingKnown || data.runtimes.some((r) => r.org_deleting);
  const waiting = data.runtimes.filter((r) => r.org_deleting);

  return (
    <div className="flex w-full max-w-[820px] flex-col gap-6" data-testid="org-settings">
      <PageHead title="Org settings" sub={`Name, sign-in, telemetry and deleting ${org.name}.`} />
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}
      {beingDeleted && (
        <Banner tone="info" title={`${org.name} is being deleted.`} testid="org-deleting">
          {waiting.length ? `Quark Cloud is still deleting ${waiting.length === 1 ? `its runtime: ${waiting[0].name}` : `its ${waiting.length} runtimes: ${waiting.map((r) => r.name).join(", ")}`}. It goes on by itself.` : "Quark Cloud is still deleting it. It goes on by itself."} No new runtime can be started meanwhile.
        </Banner>
      )}
      {!owner && <Banner tone="info" title="Only an owner changes these.">{owners.length ? `${owners.map((m) => m.user.name).join(", ")} can.` : "Ask an owner."}</Banner>}

      <section className="flex flex-col gap-2.5" aria-labelledby="set-general">
        <SectionHead id="set-general" note="How the org appears to its people.">General</SectionHead>
        <div className={box}>
          <form className="flex flex-wrap items-end gap-3 px-4 py-3" onSubmit={(e) => void saveName(e)} data-testid="org-general">
            <div className="min-w-[240px] flex-1">
              <Field label="Org name" hint="Shown in the nav and in invitations.">
                <TextInput value={name} maxLength={100} disabled={!owner || saving} onChange={(e) => setName(e.target.value)} data-testid="org-name-input" />
              </Field>
            </div>
            {owner && <Button type="submit" kind="primary" disabled={!dirty || saving} className="mb-[22px]" data-testid="org-name-save">{saving ? "Saving…" : "Save"}</Button>}
          </form>
          <Row title="Short name" testid="org-slug"
            action={<><div className="w-[220px]"><CopyField label="Short name" value={org.slug ?? ""} max={26} hoverTitle /></div>{owner && <Button onClick={() => { setSlug(org.slug ?? ""); setSlugErr(null); setRenaming(true); }} data-testid="org-slug-change">Change…</Button>}</>}>
            A short form of the org's name, for places a full name doesn't fit. No other org can use the same one.
          </Row>
          <Row title="Owners" testid="owners" action={<ButtonLink {...people}>Change on People</ButtonLink>}>
            <span className="flex flex-wrap items-center gap-x-3 gap-y-1 pt-0.5 text-control text-fg">
              {owners.map((m) => <span key={m.user.id} className="flex items-center gap-1.5"><PersonMark size={18} name={m.user.name} login={m.user.login} avatarUrl={m.user.avatar_url} />{m.user.name}</span>)}
            </span>
            Owners are admins who also name the org, make other owners and delete it. An org always keeps one.
          </Row>
        </div>
      </section>

      <section className="flex flex-col gap-2.5" aria-labelledby="set-signin">
        <SectionHead id="set-signin" note="How people prove who they are.">Sign-in</SectionHead>
        <div className={box}>
          <Row mark={<GitHubMark />} title="GitHub" action={<Badge>Always on</Badge>}>Everyone signs in to Quark Cloud with their GitHub account. A session lasts 30 days unused on each device.</Row>
          <Row title="Who can join" action={<ButtonLink {...people}>See invitations</ButtonLink>} testid="who-can-join">
            Only people with an invitation from an owner or admin.{data.invitations.length > 0 && ` ${count(data.invitations.length, "invitation")} waiting.`}
          </Row>
        </div>
      </section>

      <TelemetryPolicy org={org} />

      {owner && !beingDeleted && (
        <section className="flex flex-col gap-2.5" aria-labelledby="set-delete">
          <SectionHead id="set-delete" note="Owners only.">Delete</SectionHead>
          <div className="rounded-l border border-red/40 bg-surface-1">
            <Row title={`Delete ${org.name}`} testid="delete-org-row"
              action={<Button kind="danger" onClick={() => setDeleting(true)} data-testid="delete-org">Delete org…</Button>}>
              {`Deletes the org for everyone, with ${data.projects.length > 0 ? `its ${count(data.projects.length, "project")}, ` : "its "}${count(data.members.length, "membership")}, invitations and settings. GitHub repositories are not touched.`}
            </Row>
          </div>
        </section>
      )}

      <Dialog open={renaming} onOpenChange={setRenaming} form testid="change-slug" title="Change the short name?" keep="Keep the short name" action="Change short name" running="Changing…"
        canAct={slugOk(slug) && slug !== (org.slug ?? "")}
        onAction={async () => {
          try { await api.updateOrg(org.id, { slug }); } catch (e) {
            // Taken, or refused: say so by the field and keep the dialog open.
            setSlugErr(slugRefusal(e));
            return false;
          }
          changed(false); toast("Short name changed");
        }}>
        <p className="m-0 text-dim">The short name stands for {org.name} wherever a full name doesn't fit, such as file names. No other org can use the same one.</p>
        <Field label="New short name" hint="2 to 39 lower case letters, digits and single dashes." error={slugErr ?? (slug && !slugOk(slug) ? "That isn't a short name Quark can use." : undefined)}>
          <TextInput value={slug} mono maxLength={39} invalid={!!slugErr || (!!slug && !slugOk(slug))} onChange={(e) => { setSlug(e.target.value.toLowerCase()); setSlugErr(null); }} data-testid="org-slug-input" />
        </Field>
      </Dialog>
      <Dialog open={deleting} onOpenChange={setDeleting} danger testid="delete-org-dialog" typeToConfirm={org.name}
        title={`Delete ${org.name}?`} keep="Keep the org" action={`Delete ${org.name}`} running="Deleting…"
        consequences={[
          data.projects.length > 0
            ? `Its ${count(data.projects.length, "project")} ${data.projects.length === 1 ? "is" : "are"} deleted with ${data.projects.length === 1 ? "its" : "their"} files, tasks and history. Work that hasn't been pushed to GitHub is lost.`
            : runtimes > 0 ? `Its ${runtimes === 1 ? "runtime" : `${runtimes} runtimes`} ${runtimes === 1 ? "is" : "are"} deleted. ${runtimes === 1 ? "It holds" : "They hold"} no projects.` : "It holds no projects.",
          `Everyone loses access: its ${count(data.members.length, "membership")} and ${count(data.invitations.length, "invitation")} are deleted.`,
          "Its agent choices, GitHub connection and settings are deleted.",
          "GitHub repositories and people's own agent connections are not touched.",
        ]}
        onAction={async () => {
          try { await api.deleteOrg(org.id, org.name); }
          catch (e) {
            if (deleteOutcome(e) === "unfinished") {
              // The 502 itself says deletion is under way: remember it, so a
              // failed refresh just now can't bring Delete back or stop the wait.
              setDeleting(false); setKnown(true); await load(true);
              if (!goneRef.current && knownRef.current) toast(`${org.name} is being deleted. Quark Cloud keeps trying.`);
              return;
            }
            if (deleteOutcome(e) === "gone") { changed(true); return; }
            throw e;
          }
          changed(true);
        }}>
        This can't be undone.
      </Dialog>
    </div>
  );
}
