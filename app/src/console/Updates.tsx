// Console: Updates. Which Quark Cloud release is running, what changed in each release, and which release each
// runtime runs. Everyone sees the releases; admins and owners see every runtime and upgrade them, a member sees and
// upgrades their own. Releases come from GET /v1/releases (crates/quark-control/src/releases.rs). An admin picks how
// runtimes move to a new release: by hand, while each sleeps, or in a weekly window (crates/quark-control/src/updates.rs).
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { Badge, Banner, Button, Dialog, EmptyState, Field, OptionCards, PersonMark, QuarkLoader, Select, useToast } from "../ui";
import { api, type CloudCluster, type CloudOrg, type CloudRelease, type CloudUser, type Fleet, type OrgMember, type UpdateMode, type UpdatePolicy } from "./api";
import { PageHead, SectionHead, Table, Td, lastActive } from "./kit";
import { DAYS, changesSince, localSlot, releaseOf, releasesBehind, slotOnLocalDay, slotsOnLocalDay, windowText } from "./releaseRows";

const REPO = "https://github.com/quark-systems/quark";

function Changes({ changes, testid }: { changes: CloudRelease["changes"]; testid?: string }) {
  if (changes.length === 0) return <span className="text-s text-dim">No pull requests listed.</span>;
  return (
    <ul className="m-0 flex list-none flex-col gap-1 p-0 text-s" data-testid={testid}>
      {changes.map((c, i) => (
        <li key={i} className="min-w-0 wrap-anywhere">
          {c.title}{c.pr !== undefined && <> <a className="text-link" href={`${REPO}/pull/${c.pr}`} target="_blank" rel="noreferrer">#{c.pr}</a></>}
        </li>
      ))}
    </ul>
  );
}

function ReleaseCard({ r, running }: { r: CloudRelease; running: boolean }) {
  return (
    <section className="flex flex-col gap-2 rounded-l border border-line bg-surface-1 px-4 py-3" data-testid={`release-${r.id}`}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <span className="font-semibold">{r.id}</span>
        {running && <Badge tone="agent">Running</Badge>}
        {r.hotfix && <Badge tone="action">Hotfix</Badge>}
        <span className="text-s text-dim">{lastActive(r.deployed_at)}{r.deployed_by ? ` · by ${r.deployed_by}` : ""}</span>
        <span className="flex-1" />
        <a className="text-link font-mono text-s" href={`${REPO}/commit/${r.commit}`} target="_blank" rel="noreferrer" title={r.version}>{r.commit.slice(0, 7)}</a>
      </div>
      <Changes changes={r.changes} />
    </section>
  );
}

/** What happens to runtimes behind the newest release, in a sentence. */
function policyNote(p: UpdatePolicy | null, admin: boolean): string {
  const them = admin ? "each runtime" : "your runtime";
  switch (p?.mode) {
    case "asleep": return `Quark Cloud upgrades ${them} while it sleeps, so it wakes on the newest release.`;
    case "weekly": return `Quark Cloud upgrades ${admin ? "every runtime" : "your runtime"} ${windowText(p.day, p.hour)} your time, asleep or not.`;
    default: return admin ? "A runtime stays on its release until it is upgraded." : "Your runtime stays on its release until you upgrade it.";
  }
}

const MODES: { value: UpdateMode; label: string; description: string }[] = [
  { value: "manual", label: "By hand", description: "Runtimes stay on their release until someone presses Upgrade here." },
  { value: "asleep", label: "While asleep", description: "Each runtime is upgraded while it sleeps and wakes on the newest release. Nothing running is stopped." },
  { value: "weekly", label: "Weekly window", description: "Every runtime behind is upgraded at a set time each week, asleep or not. Anything running in it stops." },
];

/** Admins: how the org's runtimes move to a new release. */
function UpdatePolicySection({ org, policy, onSaved }: { org: CloudOrg; policy: UpdatePolicy; onSaved: (p: UpdatePolicy) => void }) {
  const toast = useToast();
  const [mode, setMode] = useState<UpdateMode>(policy.mode);
  const [slot, setSlot] = useState(policy.day * 24 + policy.hour);
  const [saving, setSaving] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const dirty = mode !== policy.mode || (mode === "weekly" && slot !== policy.day * 24 + policy.hour);
  const local = localSlot(slot);
  const save = async () => {
    setSaving(true);
    try {
      const p = await api.setUpdatePolicy(org.id, mode === "weekly" ? { mode, day: Math.floor(slot / 24), hour: slot % 24 } : { mode });
      onSaved(p); setErr(null); toast("Update policy saved");
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); } finally { setSaving(false); }
  };
  return (
    <section className="flex flex-col gap-2.5" aria-labelledby="updates-policy" data-testid="updates-policy">
      <SectionHead id="updates-policy" note="How runtimes move to a new Quark Cloud release.">Runtime updates</SectionHead>
      <div className="flex flex-col gap-3 rounded-l border border-line bg-surface-1 px-4 py-3">
        {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}
        <OptionCards name="update-mode" value={mode} options={MODES} onChange={setMode} />
        {mode === "weekly" && (
          <div className="flex flex-wrap items-start gap-3">
            <div className="min-w-[180px]">
              <Field label="Day">
                <Select value={String(local.day)} onValueChange={(v) => setSlot(slotOnLocalDay(Number(v), local.minutes))} aria-label="Day" testid="updates-day">
                  {DAYS.map((d, i) => <option key={d} value={String(i)}>{d}</option>)}
                </Select>
              </Field>
            </div>
            <div className="min-w-[180px]">
              <Field label="Starts at" hint={`Your time. Upgrades run for up to ${policy.window_hours} hours.`}>
                <Select value={String(slot)} onValueChange={(v) => setSlot(Number(v))} aria-label="Starts at" testid="updates-hour">
                  {slotsOnLocalDay(local.day).map((s) => <option key={s} value={String(s)}>{localSlot(s).time}</option>)}
                </Select>
              </Field>
            </div>
          </div>
        )}
        <div className="flex items-center gap-3">
          <Button kind="primary" disabled={!dirty || saving} onClick={() => void save()} data-testid="updates-policy-save">{saving ? "Saving…" : "Save"}</Button>
          {policy.set_by && <span className="text-s text-dim">Last set by {policy.set_by}.</span>}
        </div>
      </div>
    </section>
  );
}

interface Row { c: CloudCluster; owner: CloudUser | null; mine: boolean; release: CloudRelease | null; behind: number | null; ready: boolean }

export function Updates({ org, user }: { org: CloudOrg; user: CloudUser }) {
  const toast = useToast();
  const admin = org.role === "admin";
  const [rel, setRel] = useState<{ current: CloudRelease | null; releases: CloudRelease[] } | null>(null);
  const [runtimes, setRuntimes] = useState<{ list: CloudCluster[]; members: OrgMember[]; fleet: Fleet | null }>({ list: [], members: [], fleet: null });
  const [err, setErr] = useState<string | null>(null);
  const [ask, setAsk] = useState<Row[] | null>(null);
  const [policy, setPolicy] = useState<UpdatePolicy | null>(null);

  const load = useCallback(async (background = false) => {
    const quiet = <T,>(p: Promise<T>, d: T) => p.catch(() => d);
    try {
      // A background refresh takes no defaults and leaves the policy alone:
      // one failed request must not empty the table or take the section
      // (and unsaved edits in it) away.
      const [r, list, members, fleet, p] = await Promise.all([
        api.releases(),
        background ? api.clusters(org.id) : quiet(api.clusters(org.id), []),
        background ? api.members(org.id) : quiet(api.members(org.id), []),
        background ? api.fleet(org.id) : quiet(api.fleet(org.id), null),
        background ? null : quiet<UpdatePolicy | null>(api.updatePolicy(org.id), null),
      ]);
      setRel(r); setRuntimes({ list, members, fleet }); setErr(null);
      if (!background) setPolicy(p);
    } catch (e) { if (!background) setErr(e instanceof Error ? e.message : String(e)); }
  }, [org.id]);
  useEffect(() => { void load(); }, [load]);
  // While a runtime is being deleted, look again every 30 seconds so the
  // row follows it to the end. Hidden pages ask nothing, and look once
  // when they come back.
  useEffect(() => {
    if (!runtimes.list.some((c) => c.status === "deleting")) return;
    const tick = () => { if (document.visibilityState !== "hidden") void load(true); };
    const onVisible = () => { if (document.visibilityState === "visible") tick(); };
    const t = setInterval(tick, 30_000);
    document.addEventListener("visibilitychange", onVisible);
    return () => { clearInterval(t); document.removeEventListener("visibilitychange", onVisible); };
  }, [runtimes.list, load]);

  const rows = useMemo<Row[]>(() => !rel ? [] : runtimes.list
    .filter((c) => admin || c.created_by === user.id)
    .map((c) => {
      const release = releaseOf(c.version, rel.releases);
      return {
        c, owner: runtimes.members.find((m) => m.user.id === c.created_by)?.user ?? null, mine: c.created_by === user.id,
        release, behind: releasesBehind(release, rel.releases), ready: c.status !== "deleting" && runtimes.fleet?.clusters[c.id]?.current === false,
      };
    })
    .sort((a, b) => Number(b.mine) - Number(a.mine) || (b.behind ?? 0) - (a.behind ?? 0)), [rel, runtimes, admin, user.id]);

  if (!rel) {
    return err ? <Banner tone="danger" title="Updates didn't load." action={<Button onClick={() => void load()}>Try again</Button>}>{err}</Banner>
      : <div className="grid flex-1 place-items-center"><QuarkLoader compact title="Loading updates" /></div>;
  }
  const current = rel.current ?? rel.releases[0] ?? null;
  const ready = rows.filter((r) => r.ready);
  const whose = (r: Row) => r.mine ? "Your runtime" : r.owner ? `${r.owner.name}'s runtime` : r.c.name;
  const upgrade = async (list: Row[]) => {
    await Promise.all(list.map((r) => api.upgradeCluster(org.id, r.c.id)));
    await load();
    toast(list.length === 1 ? `${whose(list[0])} moves to ${current?.id ?? "the newest release"} when it next wakes` : `${list.length} runtimes move to ${current?.id ?? "the newest release"} when they next wake`);
  };
  const asked = ask ?? [];
  const brings = changesSince(asked.length === 1 ? asked[0].release : asked.reduce<CloudRelease | null>((o, r) => (r.behind ?? 0) > (o ? releasesBehind(o, rel.releases) ?? 0 : -1) ? r.release : o, null), rel.releases);

  return (
    <div className="flex w-full max-w-[1040px] flex-col gap-5" data-testid="updates">
      <PageHead title="Updates" sub="Which Quark Cloud release is running, and what changed in each one."
        action={admin && ready.length > 0 ? <Button kind="primary" onClick={() => setAsk(ready)} data-testid="updates-upgrade-all">
          {`Upgrade ${ready.length === 1 ? "1 runtime" : `${ready.length} runtimes`}…`}</Button> : undefined} />
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}

      {current ? (
        <section className="flex flex-col gap-2" aria-labelledby="updates-current">
          <SectionHead id="updates-current" note={`went live ${lastActive(current.deployed_at)}`}>Quark Cloud {current.id}</SectionHead>
          <p className="m-0 text-s text-dim">Version <span className="font-mono">{current.version}</span></p>
        </section>
      ) : <EmptyState title="No releases recorded yet">This Quark Cloud was deployed before releases were recorded. Its next deploy starts the history.</EmptyState>}

      <section className="flex flex-col gap-2.5" aria-labelledby="updates-runtimes">
        <SectionHead id="updates-runtimes" count={rows.length} note={policyNote(policy, admin)}>
          {admin ? "Runtimes" : "Your runtime"}
        </SectionHead>
        <Table label={`Runtimes in ${org.name}`} testid="updates-runtimes"
          head={[{ label: "Person" }, { label: "Release" }, { label: "Status" }, { label: "Actions", hidden: true }]}
          empty={rows.length === 0 ? <span className="text-dim">No runtimes yet.</span> : undefined}>
          {rows.map((r) => (
            <tr key={r.c.id} data-testid={`updates-row-${r.c.id}`}>
              <Td grow><span className="flex min-w-0 items-center gap-2">
                <PersonMark name={r.owner?.name ?? r.c.name} login={r.owner?.login} avatarUrl={r.owner?.avatar_url} />
                <span className="truncate">{r.mine ? "You" : r.owner?.name ?? r.c.name}</span>
              </span></Td>
              <Td><span title={r.c.version ?? undefined}>{r.release?.id ?? <span className="font-mono text-s">{r.c.version ?? "—"}</span>}</span></Td>
              <Td>{r.c.status === "deleting" ? <span className="text-dim">Deleting</span>
                : r.ready ? <Badge tone="action">{r.behind ? `${r.behind} ${r.behind === 1 ? "release" : "releases"} behind` : "Upgrade ready"}</Badge>
                : r.behind === 0 || (r.release && r.behind === null) ? <span className="text-dim">Up to date</span>
                : r.behind ? <span className="text-dim">{`${r.behind} ${r.behind === 1 ? "release" : "releases"} behind`}</span>
                : <span className="text-dim">—</span>}</Td>
              <Td right>{r.ready && (admin || r.mine) && <Button onClick={() => setAsk([r])} data-testid={`updates-upgrade-${r.c.id}`}>Upgrade…</Button>}</Td>
            </tr>
          ))}
        </Table>
      </section>

      {admin && policy?.available && <UpdatePolicySection key={`${policy.mode}-${policy.day}-${policy.hour}`} org={org} policy={policy} onSaved={setPolicy} />}

      <section className="flex flex-col gap-2.5" aria-labelledby="updates-history">
        <SectionHead id="updates-history" count={rel.releases.length}>Release history</SectionHead>
        {rel.releases.map((r) => <ReleaseCard key={r.id} r={r} running={r.id === current?.id} />)}
      </section>

      <Dialog open={!!ask} onOpenChange={() => setAsk(null)} testid="updates-upgrade"
        title={asked.length === 1 ? `Upgrade ${asked[0].mine ? "your runtime" : whose(asked[0])} to ${current?.id}?` : `Upgrade ${asked.length} runtimes to ${current?.id}?`}
        keep="Not now" action="Upgrade" running="Upgrading…"
        consequences={["Each one goes to sleep first, so anything running in it stops.", "It wakes on its next use with its files, projects and tasks."]}
        onAction={() => upgrade(asked)}>
        {brings.length > 0 && <><p className="m-0 font-semibold">What it brings</p><Changes changes={brings} testid="updates-brings" /></>}
      </Dialog>
    </div>
  );
}
