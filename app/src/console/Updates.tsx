// Console: Updates. Which Quark Cloud release is running, what changed in each release, and which release each
// runtime runs. Everyone sees the releases; admins and owners see every runtime and upgrade them, a member sees and
// upgrades their own. Releases come from GET /v1/releases (crates/quark-control/src/releases.rs).
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { Badge, Banner, Button, Dialog, EmptyState, PersonMark, QuarkLoader, useToast } from "../ui";
import { api, type CloudCluster, type CloudOrg, type CloudRelease, type CloudUser, type Fleet, type OrgMember } from "./api";
import { PageHead, SectionHead, Table, Td, lastActive } from "./kit";
import { changesSince, releaseOf, releasesBehind } from "./releaseRows";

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

interface Row { c: CloudCluster; owner: CloudUser | null; mine: boolean; release: CloudRelease | null; behind: number | null; ready: boolean }

export function Updates({ org, user }: { org: CloudOrg; user: CloudUser }) {
  const toast = useToast();
  const admin = org.role === "admin";
  const [rel, setRel] = useState<{ current: CloudRelease | null; releases: CloudRelease[] } | null>(null);
  const [runtimes, setRuntimes] = useState<{ list: CloudCluster[]; members: OrgMember[]; fleet: Fleet | null }>({ list: [], members: [], fleet: null });
  const [err, setErr] = useState<string | null>(null);
  const [ask, setAsk] = useState<Row[] | null>(null);

  const load = useCallback(async () => {
    const quiet = <T,>(p: Promise<T>, d: T) => p.catch(() => d);
    try {
      const [r, list, members, fleet] = await Promise.all([
        api.releases(), quiet(api.clusters(org.id), []), quiet(api.members(org.id), []), quiet(api.fleet(org.id), null),
      ]);
      setRel(r); setRuntimes({ list, members, fleet }); setErr(null);
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
  }, [org.id]);
  useEffect(() => { void load(); }, [load]);

  const rows = useMemo<Row[]>(() => !rel ? [] : runtimes.list
    .filter((c) => admin || c.created_by === user.id)
    .map((c) => {
      const release = releaseOf(c.version, rel.releases);
      return {
        c, owner: runtimes.members.find((m) => m.user.id === c.created_by)?.user ?? null, mine: c.created_by === user.id,
        release, behind: releasesBehind(release, rel.releases), ready: runtimes.fleet?.clusters[c.id]?.current === false,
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
    toast(list.length === 1 ? `${whose(list[0])} moves to ${current?.id ?? "the newest release"} on its next wake` : `${list.length} runtimes move to ${current?.id ?? "the newest release"} on their next wake`);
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
        <SectionHead id="updates-runtimes" count={rows.length} note={admin ? "Each person's runtime moves to a new release when it next wakes, or when you upgrade it." : "Your runtime moves to a new release when it next wakes, or when you upgrade it."}>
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
              <Td>{r.ready ? <Badge tone="action">{r.behind ? `${r.behind} ${r.behind === 1 ? "release" : "releases"} behind` : "Upgrade ready"}</Badge>
                : r.behind === 0 || (r.release && r.behind === null) ? <span className="text-dim">Up to date</span>
                : r.behind ? <span className="text-dim">{`${r.behind} behind · moves on next wake`}</span>
                : <span className="text-dim">—</span>}</Td>
              <Td right>{r.ready && (admin || r.mine) && <Button onClick={() => setAsk([r])} data-testid={`updates-upgrade-${r.c.id}`}>Upgrade…</Button>}</Td>
            </tr>
          ))}
        </Table>
      </section>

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
