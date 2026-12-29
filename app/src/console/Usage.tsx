// Console: Usage (admins and owners). What is running in the org and what it has used this month.
// Each person has one runtime that holds all their projects; it sleeps when idle and usage stops.
// This is the one page that names a runtime. A row opens a drawer with what is known about that
// runtime and what an admin can do to it: put it to sleep, upgrade it, delete it.
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { Badge, Banner, Button, CopyField, Dialog, Drawer, EmptyState, Facts, PersonMark, QuarkLoader, StatePill, StatTile, UsageBar, useToast } from "../ui";
import { api, ApiError, ownerId, type CloudCluster, type CloudOrg, type CloudUser, type Fleet, type LiveCluster, type OrgMember, type OrgProject, type Usage as UsageData } from "./api";
import { Table, Td, PageHead, SectionHead, lastActive } from "./kit";
import { clusterRow, deleteOutcome, hours, needsAttention, when, type ClusterRow } from "./model";
import { compare, gib, lastDays, monthLabel, usageCsv } from "./usageRows";

interface Data { runtimes: CloudCluster[]; members: OrgMember[]; projects: OrgProject[]; fleet: Fleet | null; usage: UsageData | null }
interface Row { c: CloudCluster; r: ClusterRow; live?: LiveCluster; owner: CloudUser | null; mine: boolean; hours: number; projects: OrgProject[]; storage?: number | null; last: string | null }

type Ask = { kind: "delete" | "upgrade"; row: Row } | { kind: "upgrade-all" };

export function Usage({ org, user, runtime, show }: {
  org: CloudOrg; user: CloudUser;
  /** The runtime whose drawer is open, from the address. */
  runtime: string | null;
  show: (runtime: string | null) => void;
}) {
  const toast = useToast();
  const [data, setData] = useState<Data | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  /** The runtime a wake was just refused for: the cluster has no room. */
  const [full, setFull] = useState<string | null>(null);
  const [ask, setAsk] = useState<Ask | null>(null);
  /** A calm notice, tied to the runtime it is about: it drops when that runtime is no longer listed. */
  const [notice, setNotice] = useState<{ id: string; text: string } | null>(null);
  const fail = (e: unknown) => setErr(e instanceof Error ? e.message : String(e));

  const load = useCallback(async (): Promise<CloudCluster[] | undefined> => {
    try {
      const quiet = <T,>(p: Promise<T>, d: T) => p.catch(() => d);
      const [runtimes, members, projects, fleet, usage] = await Promise.all([
        api.clusters(org.id), quiet(api.members(org.id), []), quiet(api.projects(org.id), []), quiet(api.fleet(org.id), null), quiet(api.usage(org.id), null),
      ]);
      setData({ runtimes, members, projects, fleet, usage }); setErr(null);
      return runtimes;
    } catch (e) { fail(e); }
  }, [org.id]);
  useEffect(() => {
    void load();
    const t = setInterval(() => void load(), 30_000);
    return () => clearInterval(t);
  }, [load]);

  const rows = useMemo<Row[]>(() => (data?.runtimes ?? []).map((c) => {
    const live = data!.fleet?.clusters[c.id];
    const u = data!.usage?.clusters[c.id];
    return {
      c, live, r: clusterRow(c, live, data!.members), owner: data!.members.find((m) => m.user.id === c.created_by)?.user ?? null, mine: c.created_by === user.id,
      hours: u?.awake_hours ?? 0, projects: data!.projects.filter((p) => p.runtime === c.id), storage: u?.storage_bytes ?? live?.size?.storage_bytes, last: u?.last_awake ?? c.last_seen,
    };
  }).sort((a, b) => b.hours - a.hours || a.r.name.localeCompare(b.r.name)), [data, user.id]);

  if (!data) {
    return err ? <Banner tone="danger" title="Usage didn't load." action={<Button onClick={() => void load()}>Try again</Button>}>{err}</Banner>
      : <div className="grid flex-1 place-items-center"><QuarkLoader compact title="Loading usage" /></div>;
  }

  const who = (r: Row) => r.owner?.name ?? r.r.name;
  const whose = (r: Row) => r.mine ? "Your runtime" : r.owner ? `${r.owner.name}'s runtime` : r.r.name;
  const total = rows.reduce((n, r) => n + r.hours, 0);
  const top = Math.max(1, ...rows.map((r) => r.hours));
  const n = (f: ClusterRow["filter"]) => f === "attention" ? rows.filter((r) => needsAttention(r.r)).length : rows.filter((r) => r.r.filter === f).length;
  const storageKnown = rows.some((r) => typeof r.storage === "number");
  const storage = rows.reduce((s, r) => s + (r.storage ?? 0), 0);
  const outdated = rows.filter((r) => r.r.outdated);
  const sel = rows.find((r) => r.c.id === runtime) ?? null;
  const month = data.usage ? monthLabel(data.usage.from) : null;
  const trend = data.usage ? compare(total, data.usage.previous_awake_hours_to_date, data.usage.from) : null;
  const cap = data.fleet?.capacity;
  // The runtime that has been awake with no agent working for longest: the one to put to sleep when another can't wake.
  const idlest = rows.filter((r) => r.r.stateLabel === "Running" && (r.live?.idle_minutes ?? 0) > 0).sort((a, b) => (b.live!.idle_minutes ?? 0) - (a.live!.idle_minutes ?? 0))[0];

  const act = async (id: string, f: () => Promise<unknown>, said: string) => {
    setBusy(id);
    try { await f(); await load(); toast(said); } catch (e) { fail(e); } finally { setBusy(null); }
  };
  const wake = async (r: Row) => {
    setBusy(r.c.id); setFull(null);
    try { await api.wakeCluster(org.id, r.c.id); await load(); toast(`${whose(r)} is waking`); }
    catch (e) {
      if (e instanceof ApiError && e.code === "no_room") setFull(r.c.id);
      else fail(e);
    } finally { setBusy(null); }
  };
  const sleep = (r: Row) => act(r.c.id, () => api.suspendCluster(org.id, r.c.id), `${whose(r)} is asleep. It wakes on its next use.`);
  /** "Try again" belongs in a notice only once a try has failed, as the reloaded
   *  runtime says: a 502 while the first ask still runs is not a failed try. */
  const tryAgainPart = (fresh: CloudCluster[] | undefined, id: string) =>
    (fresh?.find((c) => c.id === id)?.delete_attempts ?? 0) >= 1 ? ", and you can try again" : "";
  const unfinishedNotice = (r: Row, fresh: CloudCluster[] | undefined) =>
    `${whose(r)} isn't deleted yet. Quark Cloud keeps trying${tryAgainPart(fresh, r.c.id)}.`;
  /** Try again on a `deleting` runtime: 502 means not finished yet, 404 means it is gone. */
  const retryDelete = async (r: Row) => {
    setBusy(r.c.id);
    try {
      await api.deleteCluster(org.id, r.c.id);
      show(null); await load(); toast(`${whose(r)} is deleted`);
    } catch (e) {
      const out = deleteOutcome(e);
      if (out === "unfinished") { setNotice({ id: r.c.id, text: unfinishedNotice(r, await load()) }); }
      else if (out === "gone") { show(null); await load(); toast(`${whose(r)} is deleted`); }
      else fail(e);
    } finally { setBusy(null); }
  };
  const download = () => {
    const text = usageCsv(rows.map((r) => ({ person: who(r), login: r.owner?.login ?? "", state: r.r.stateLabel, hours: r.hours, projects: r.projects.length, storageBytes: r.storage, lastAwake: r.last, id: r.c.id })));
    const a = document.createElement("a");
    a.href = URL.createObjectURL(new Blob([text], { type: "text/csv" }));
    a.download = `${org.slug ?? "usage"}-usage-${data.usage?.from.slice(0, 7) ?? "month"}.csv`;
    a.click();
    URL.revokeObjectURL(a.href);
  };
  const days = sel ? lastDays(data.usage, sel.c.id, new Date()) : [];
  const dayTop = Math.max(1, ...days.map((d) => d.hours));
  const askRow = ask && "row" in ask ? ask.row : null;

  return (
    <div className="flex w-full max-w-[1040px] flex-col gap-5" data-testid="usage">
      <PageHead title="Usage" sub={`What is running in ${org.name} and what it has used.`}
        action={<span className="flex flex-wrap items-center gap-3">
          {month && <span className="text-dim" data-testid="usage-month">{month}</span>}
          {outdated.length > 0 && <Button onClick={() => setAsk({ kind: "upgrade-all" })} data-testid="upgrade-all">{`Upgrade ${outdated.length === 1 ? "1 runtime" : `${outdated.length} runtimes`}…`}</Button>}
          <Button onClick={download} disabled={rows.length === 0} data-testid="usage-csv">Download CSV</Button>
        </span>} />
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}
      {notice && data.runtimes.some((c) => c.id === notice.id) && <Banner tone="info" title="Deletion has begun." testid="usage-deleting-notice" action={<Button onClick={() => setNotice(null)}>Dismiss</Button>}>{notice.text}</Banner>}
      {data.fleet && !data.fleet.reachable && rows.length > 0 && <Banner tone="info" title="Quark Cloud can't reach the cluster right now.">States below are as last recorded and may be out of date.</Banner>}
      {rows.filter((r) => r.r.problem).map((r) => (
        <Banner key={r.c.id} tone={r.c.status === "deleting" ? "info" : "danger"} title={`${whose(r)}: ${r.r.stateLabel.toLowerCase()}.`} testid="usage-problem"
          action={<Button onClick={() => show(r.c.id)}>See why</Button>}>{r.r.problem}{r.r.deleting && (r.r.deleteAttempts ?? 0) >= 1 ? " You can try again." : ""}</Banner>
      ))}

      {rows.length === 0 ? (
        <EmptyState title="Nothing has run yet">Each person's usage starts with their first project.</EmptyState>
      ) : (
        <>
          <div className="grid grid-cols-[repeat(auto-fit,minmax(200px,1fr))] gap-3">
            <StatTile label="Runtime hours" value={hours(total)} context={trend ?? (month ? `Awake time in ${month.split(" ")[0]}` : "Awake time this month")} testid="stat-hours" />
            <StatTile label="Awake now" value={`${n("running")} of ${rows.length}`} testid="stat-awake"
              context={[n("asleep") && `${n("asleep")} asleep`, n("attention") && `${n("attention")} ${n("attention") === 1 ? "needs" : "need"} attention`, cap && `the cluster holds ${cap.max_awake} awake at once`].filter(Boolean).join(" · ") || "All awake"} />
            {storageKnown && <StatTile label="Storage" value={gib(storage)} context="Kept while runtimes sleep" testid="stat-storage" />}
          </div>

          <section className="flex flex-col gap-2.5">
            <SectionHead note="Each person has one runtime that holds all their projects. It sleeps when idle and usage stops.">By person</SectionHead>
            <Table label="Usage by person" testid="usage-rows"
              head={[{ label: "Person" }, { label: "Runtime" }, { label: "Awake this month", className: "w-[220px]" }, { label: "Projects" }, ...(storageKnown ? [{ label: "Storage" }] : []), { label: "Last awake" }]}>
              {rows.map((r) => (
                <tr key={r.c.id} data-testid="usage-row" className="hover:bg-selection-subtle">
                  <Td grow>
                    <button type="button" onClick={() => show(r.c.id)} aria-label={`${whose(r)}: details`} data-testid="usage-open"
                      className="flex max-w-full min-w-0 cursor-pointer items-center gap-2.5 rounded-s border-0 bg-transparent p-0 text-left font-sans text-control text-fg hover:underline hover:underline-offset-3 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent">
                      <PersonMark name={who(r)} login={r.owner?.login} avatarUrl={r.owner?.avatar_url} />
                      <span className="truncate font-semibold">{who(r)}</span>{r.mine && <Badge>You</Badge>}
                    </button>
                  </Td>
                  <Td><StatePill state={r.r.state} label={r.r.stateLabel} /></Td>
                  <Td><UsageBar used={r.hours} max={top} value={hours(r.hours)} label={`Runtime hours, ${who(r)}`} /></Td>
                  <Td className="tabular-nums text-dim">{r.projects.length}</Td>
                  {storageKnown && <Td className="tabular-nums text-dim">{gib(r.storage)}</Td>}
                  <Td className="text-dim">{r.r.stateLabel === "Running" ? "Now" : lastActive(r.last)}</Td>
                </tr>
              ))}
            </Table>
            <p className="m-0 text-s text-dim">Awake time is measured from each runtime's heartbeat. Asleep, a runtime uses storage only.</p>
          </section>
        </>
      )}

      <Drawer open={!!sel} onOpenChange={(o) => { if (!o) show(null); }} kicker="Runtime" title={sel ? who(sel) : ""} testid="usage-drawer"
        footer={sel ? (
          <>
            {sel.c.status === "deleting" && (sel.r.deleteAttempts ?? 0) >= 1 ? (
              <Button aria-busy={busy === sel.c.id || undefined} onClick={() => { if (!busy) void retryDelete(sel); }} data-testid="runtime-retry-delete">{busy === sel.c.id ? "Deleting…" : "Try again"}</Button>
            ) : sel.c.status === "deleting" ? null : (
              <>
                <Button kind="danger" disabled={busy === sel.c.id} onClick={() => setAsk({ kind: "delete", row: sel })} data-testid="runtime-delete">Delete runtime…</Button>
                {sel.r.outdated && <Button disabled={busy === sel.c.id} onClick={() => setAsk({ kind: "upgrade", row: sel })} data-testid="runtime-upgrade">Upgrade…</Button>}
              </>
            )}
            {sel.c.status !== "deleting" && sel.r.stateLabel === "Running" && sel.c.region === "cluster" && <Button aria-busy={busy === sel.c.id || undefined} onClick={() => { if (!busy) void sleep(sel); }} data-testid="runtime-sleep">{busy === sel.c.id ? "Putting to sleep…" : "Put to sleep"}</Button>}
          </>
        ) : undefined}>
        {sel && (
          <>
            {sel.r.problem && (
              <Banner tone={sel.c.status === "deleting" ? "info" : "danger"} title={`${sel.r.stateLabel}.`}
                action={sel.c.status === "deleting" && (sel.r.deleteAttempts ?? 0) >= 1 ? <Button aria-busy={busy === sel.c.id || undefined} onClick={() => { if (!busy) void retryDelete(sel); }} data-testid="usage-retry-delete">{busy === sel.c.id ? "Deleting…" : "Try again"}</Button>
                  : sel.r.stateLabel === "Can't wake" ? <Button aria-busy={busy === sel.c.id || undefined} onClick={() => { if (!busy) void wake(sel); }} data-testid="usage-wake">{busy === sel.c.id ? "Waking…" : "Try waking again"}</Button> : undefined}>
                {sel.r.problem}{sel.r.deleting && (sel.r.deleteAttempts ?? 0) >= 1 ? " You can try again." : ""}{cap && sel.r.stateLabel === "Can't wake" ? ` The cluster holds ${cap.max_awake === 1 ? "1 runtime" : `${cap.max_awake} runtimes`} awake at once and ${cap.awake} ${cap.awake === 1 ? "is" : "are"} awake. It wakes when one sleeps.` : ""}
                {full === sel.c.id && <span className="mt-1 block font-medium" role="status" data-testid="usage-no-room">Still no room. Put a runtime that is awake to sleep, then try again.</span>}
              </Banner>
            )}
            <Facts rows={[
              ["State", <StatePill key="s" state={sel.r.state} label={sel.r.stateLabel} />],
              ...(sel.live?.wake_error_since ? [["Since", lastActive(sel.live.wake_error_since)] as [string, React.ReactNode]] : []),
              ...(sel.c.status === "deleting" && (sel.r.deleteAttempts ?? 0) >= 1 && sel.c.last_delete_attempt_at ? [["Last try", when(sel.c.last_delete_attempt_at, Date.now())] as [string, React.ReactNode]] : []),
              ["Projects", sel.projects.length ? <span key="p" className="flex flex-col gap-0.5 wrap-anywhere">{sel.projects.map((p) => <span key={p.id}>{p.name}</span>)}</span> : "None"],
              ["Hosts", sel.r.hosts],
              ...(sel.live?.size?.memory_bytes || sel.storage ? [["Size", [sel.live?.size?.memory_bytes && `${gib(sel.live.size.memory_bytes)} memory`, typeof sel.storage === "number" && `${gib(sel.storage)} storage`].filter(Boolean).join(" · ")] as [string, React.ReactNode]] : []),
              ["Version", <span key="v">{sel.r.version}{sel.r.outdated && <span className="text-dim"> · a newer one is ready</span>}</span>],
              ["Created", new Date(sel.c.created_at).toLocaleDateString(undefined, { dateStyle: "medium" })],
              ["Last awake", sel.r.stateLabel === "Running" ? "Now" : lastActive(sel.last)],
              ["Runtime ID", <CopyField key="id" label="Runtime ID" value={sel.c.id} max={20} hoverTitle />],
            ]} />
            <div className="flex flex-col gap-2">
              <div className="flex items-baseline justify-between gap-2"><b className="font-semibold">Awake, last 14 days</b><span className="text-s text-dim">{hours(sel.hours)} this month</span></div>
              <div role="img" aria-label={`Awake hours on each of the last 14 days: ${days.map((d) => hours(d.hours)).join(", ")}`} className="flex h-16 items-end gap-1" data-testid="usage-days">
                {days.map((d) => <span key={d.day} title={`${d.day}: ${hours(d.hours)}`} className="flex-1 rounded-t-[2px] bg-accent" style={{ height: `${Math.max(d.hours > 0 ? 6 : 2, Math.round((d.hours / dayTop) * 100))}%`, opacity: d.hours > 0 ? 1 : 0.25 }} />)}
              </div>
              <div className="flex justify-between text-s text-dim"><span>{new Date(`${days[0].day}T00:00:00Z`).toLocaleDateString(undefined, { month: "short", day: "numeric", timeZone: "UTC" })}</span><span>Today</span></div>
            </div>
            {sel.r.stateLabel === "Can't wake" && idlest && idlest.c.id !== sel.c.id && (
              <div className="flex flex-col gap-2 rounded-m border border-line bg-surface-1 p-3" data-testid="usage-idlest">
                <b className="font-semibold">Awake now and idle longest</b>
                <div className="flex items-center gap-2.5">
                  <PersonMark name={who(idlest)} login={idlest.owner?.login} avatarUrl={idlest.owner?.avatar_url} />
                  <span className="flex min-w-0 flex-1 flex-col"><span className="truncate font-medium">{who(idlest)}</span><span className="text-s text-dim">Running · no agent working for {idlest.live!.idle_minutes} min</span></span>
                  <Button aria-busy={busy === idlest.c.id || undefined} onClick={() => { if (!busy) void sleep(idlest); }}>{busy === idlest.c.id ? "Putting to sleep…" : "Put to sleep"}</Button>
                </div>
              </div>
            )}
          </>
        )}
      </Drawer>

      <Dialog open={ask?.kind === "delete"} onOpenChange={() => setAsk(null)} danger testid="delete-runtime" typeToConfirm={askRow ? who(askRow) : undefined}
        title={askRow ? `Delete ${askRow.mine ? "your runtime" : `${who(askRow)}'s runtime`}?` : ""} keep="Keep runtime" action="Delete runtime" running="Deleting…"
        consequences={askRow ? [
          askRow.projects.length ? `${askRow.projects.length === 1 ? `The project ${askRow.projects[0].name} is` : `Its ${askRow.projects.length} projects are`} deleted with it, with ${askRow.projects.length === 1 ? "its" : "their"} files, tasks and history.` : "It holds no projects.",
          "Work that hasn't been pushed to GitHub is lost.",
          `${askRow.mine ? "You get" : `${who(askRow).split(/\s+/)[0]} gets`} a new, empty runtime with ${askRow.mine ? "your" : "their"} next project.`,
        ] : undefined}
        onAction={async () => {
          if (!askRow) return;
          try { await api.deleteCluster(org.id, askRow.c.id); }
          catch (e) {
            const out = deleteOutcome(e);
            if (out === "unfinished") {
              // Deletion has begun and goes on by itself: close, reload, say so plainly.
              setAsk(null); show(null);
              const fresh = await load();
              setNotice({ id: askRow.c.id, text: `${whose(askRow)} is being deleted. Quark Cloud keeps trying${tryAgainPart(fresh, askRow.c.id)}.` });
              return;
            }
            if (out === "gone") { setAsk(null); show(null); await load(); toast(`${whose(askRow)} is deleted`); return; }
            throw e;
          }
          show(null); await load(); toast(`${whose(askRow)} was deleted`);
        }}>
        This can't be undone.
      </Dialog>
      <Dialog open={ask?.kind === "upgrade" || ask?.kind === "upgrade-all"} onOpenChange={() => setAsk(null)} testid="upgrade-runtime"
        title={ask?.kind === "upgrade-all" ? `Upgrade ${outdated.length === 1 ? "1 runtime" : `${outdated.length} runtimes`} to the newest version?` : askRow ? `Upgrade ${askRow.mine ? "your runtime" : `${who(askRow)}'s runtime`}?` : ""}
        keep="Not now" action="Upgrade" running="Upgrading…"
        consequences={["Each one goes to sleep first, so anything running in it stops.", "It wakes on its next use with its files, projects and tasks."]}
        onAction={async () => {
          const list = ask?.kind === "upgrade-all" ? outdated : askRow ? [askRow] : [];
          await Promise.all(list.map((r) => api.upgradeCluster(org.id, r.c.id)));
          await load();
          toast(list.length === 1 ? `${whose(list[0])} is moving to the newest release` : `${list.length} runtimes are moving to the newest release`);
        }}>
        The newest version has Quark's latest fixes.
      </Dialog>
    </div>
  );
}
