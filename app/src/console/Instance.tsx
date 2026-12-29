// Console: the instance admin's pages, the Quark Cloud Platform scope (deployment admins only). They
// cover every org on this Quark Cloud: Overview (health, numbers, alarms, nodes), Fleet (orgs >
// runtimes > worker hosts, or the nodes and what each holds), Alarms (Needs you, Repairing by itself,
// Watching, Repaired) and Access. Repairs run by themselves and a runtime's owner hears first
// (crates/quark-control/src/instance.rs), so there are no repair buttons: an admin may snooze an
// alarm or follow its link. Names, states and use only, never what is in a project.
import React, { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlarmRow, Banner, Button, CopyField, Dialog, Drawer, EmptyState, Facts, Field, FilterChip, GroupChip, Icon, LineChart, Meter, NodeCard, PersonMark,
  QuarkLoader, SearchBox, SegmentedControl, StackBar, StatePill, StatusDot, StatTile, TextInput, TreeCell, buttonClass, meterLevel, useToast,
  type StackSegment,
} from "../ui";
import { api, ApiError, type HistoryWindow, type InstanceAlarm, type InstanceFleet, type InstanceHistory, type InstanceNode, type InstanceOrg, type InstanceRuntime } from "./api";
import {
  alarmNote, alarmWhen, bytes, canRemoveAnyway, checks, checksLine, clock, deletingNote, events, metricsNote, counted, healthLine, holds, hostWord, lasted, matches, nodeWord, onlyWakeNode, orgGroups, runtimeName,
  runtimeWord, sortAlarms, troubled, wakeAction, worst, type Check,
} from "./instanceModel";
import { PageHead, SectionHead, Table, Td } from "./kit";

const REFRESH_MS = 30_000;
const ALARMS_EVENT = "quark:instance-alarms";

/** The fleet, kept fresh every 30 seconds while a page shows it. */
export function useInstanceFleet() {
  const [fleet, setFleet] = useState<InstanceFleet | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const load = useCallback(async () => {
    setLoading(true);
    try {
      const f = await api.instanceFleet();
      setFleet(f); setErr(null);
      // The nav's alarm count follows what the page just read.
      dispatchEvent(new CustomEvent(ALARMS_EVENT, { detail: f.alarm_counts }));
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
    finally { setLoading(false); }
  }, []);
  useEffect(() => {
    void load();
    const t = setInterval(() => { if (!document.hidden) void load(); }, REFRESH_MS);
    return () => clearInterval(t);
  }, [load]);
  return { fleet, err, loading, load };
}

function Updated({ fleet, loading, load }: { fleet: InstanceFleet; loading: boolean; load: () => void }) {
  const [, tick] = useState(0);
  useEffect(() => { const t = setInterval(() => tick((n) => n + 1), 5000); return () => clearInterval(t); }, []);
  const s = Math.max(0, Math.round((Date.now() - Date.parse(fleet.at)) / 1000));
  return (
    <span className="flex items-center gap-2.5">
      <span className="text-s text-faint" data-testid="instance-updated">{s < 5 ? "Updated just now" : s < 60 ? `Updated ${s}s ago` : `Updated ${lasted(fleet.at)} ago`}</span>
      <Button onClick={load} disabled={loading} data-testid="instance-refresh"><Icon name="restore" size={14} />Refresh</Button>
    </span>
  );
}

function Loading({ err, load, what }: { err: string | null; load: () => void; what: string }) {
  return err
    ? <Banner tone="danger" title={`${what} didn't load.`} action={<Button onClick={load}>Try again</Button>}>{err}</Banner>
    : <div className="grid flex-1 place-items-center"><QuarkLoader compact title={`Loading ${what.toLowerCase()}`} /></div>;
}

const pct = (n: number | null | undefined) => (n == null ? "—" : `${Math.round(n)}%`);
const level = (n: number | null | undefined, warn: number, crit: number) => {
  const l = n == null ? "ok" : meterLevel(n, warn, crit);
  return l === "ok" ? undefined : l;
};

// ---- Overview ---------------------------------------------------------------------------------

export function InstanceOverview({ link, go }: {
  link: (p: "instance-alarms" | "instance-fleet") => { href: string; onClick: (e: React.MouseEvent) => void };
  go: (p: "instance-alarms") => void;
}) {
  const { fleet, err, loading, load } = useInstanceFleet();
  const [node, setNode] = useState<string | null>(null);
  if (!fleet) return <Loading err={err} load={() => void load()} what="The fleet" />;
  const t = fleet.totals, th = fleet.thresholds;
  const w = worst(fleet.alarm_counts);
  const open = sortAlarms(fleet.alarms.filter(counted)).slice(0, 5);
  const types = [...new Set(fleet.nodes.map((n) => n.instance_type).filter(Boolean))];
  const zones = new Set(fleet.nodes.map((n) => n.zone).filter(Boolean)).size;
  const workers = t.workers ? Object.values(t.workers).reduce((a, b) => a + b, 0) : null;
  return (
    <div className="flex w-full max-w-[1200px] flex-col gap-5" data-testid="instance-overview">
      <PageHead title="Overview" sub="How this Quark Cloud is doing right now, across every org." action={<Updated fleet={fleet} loading={loading} load={() => void load()} />} />
      {err && <Banner tone="danger" title="The last refresh didn't work.">{err}</Banner>}
      <div className="flex flex-wrap items-center gap-3 rounded-l border border-line bg-surface-1 px-4 py-3" data-testid="instance-health">
        <StatePill state={w === "ok" ? "done" : w} label={w === "ok" ? "Healthy" : w === "needs" ? "Needs you" : w === "busy" ? "Repairing" : "Watching"} />
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="font-semibold">{healthLine(fleet.alarm_counts)}</span>
          <span className="text-s text-dim">
            {fleet.cluster_reachable ? "Quark Cluster answering" : "Quark Cluster not answering"}
            {" · "}{fleet.metrics.ok ? "Metrics from Prometheus" : fleet.metrics.set_up === false ? "Monitoring not set up" : "No metrics"}
          </span>
        </span>
        {w !== "ok" && <a {...link("instance-alarms")} className={buttonClass("secondary")}>See alarms</a>}
      </div>
      <div className="grid grid-cols-[repeat(auto-fill,minmax(170px,1fr))] gap-3" data-testid="instance-tiles">
        <StatTile label="Nodes" value={`${t.nodes_ready} of ${t.nodes}`} context="ready" level={t.nodes && t.nodes_ready < t.nodes ? "warn" : undefined}>
          {types.length > 0 && <span className="text-s text-dim">{types.join(", ")}{zones > 1 ? `, ${zones} zones` : ""}</span>}
        </StatTile>
        <StatTile label="CPU" value={pct(t.cpu?.percent)} context={t.cpu?.total ? `of ${Math.round(t.cpu.total)} cores` : "not known"}>
          <Meter percent={t.cpu?.percent ?? null} label="CPU, all nodes" warnAt={th.warn} critAt={th.crit} compact />
        </StatTile>
        <StatTile label="Memory" value={pct(t.memory?.percent)} context={t.memory?.total ? `${bytes(t.memory.used)} of ${bytes(t.memory.total)}` : "not known"}
          level={level(t.memory?.percent, th.warn, th.crit)}>
          <Meter percent={t.memory?.percent ?? null} label="Memory, all nodes" warnAt={th.warn} critAt={th.crit} compact />
        </StatTile>
        <StatTile label="Disk" value={pct(t.disk?.percent)} context={t.disk?.total ? `${bytes(t.disk.used)} of ${bytes(t.disk.total)}` : "not known"}
          level={level(t.disk?.percent, th.warn, th.crit)}>
          <Meter percent={t.disk?.percent ?? null} label="Disk, all nodes" warnAt={th.warn} critAt={th.crit} compact />
        </StatTile>
        <StatTile label="Runtimes awake" value={`${t.runtimes_awake} of ${t.runtimes}`} context={`${t.projects} projects in ${t.orgs} orgs`} />
        <StatTile label="Worker hosts" value={`${t.worker_hosts_awake} of ${t.worker_hosts}`} context={workers != null ? `awake · ${workers} worker pods` : "awake"} />
      </div>
      <div className="grid gap-4 lg:grid-cols-[minmax(0,1.15fr)_minmax(0,1fr)]">
        <section className="flex min-w-0 flex-col gap-2.5">
          <SectionHead right={<a {...link("instance-alarms")} className="text-link">All alarms</a>}>Alarms</SectionHead>
          <div className="rounded-l border border-line bg-surface-1" data-testid="instance-overview-alarms">
            {open.length === 0
              ? <EmptyState title="No alarms">Repairs that run by themselves, and anything that needs you, show here.</EmptyState>
              : open.map((a) => <AlarmRow key={a.id} state={a.state} title={a.title} where={a.place} since={alarmWhen(a)} onOpen={() => go("instance-alarms")} />)}
          </div>
        </section>
        <History node={null} thresholds={th} />
      </div>
      <section className="flex flex-col gap-2.5">
        <SectionHead note="The machines the Quark Cluster runs on. Select one for what it holds.">Nodes</SectionHead>
        <NodesTable fleet={fleet} open={setNode} />
      </section>
      <ChecksAndEvents fleet={fleet} />
      <NodeDrawer fleet={fleet} name={node} close={() => setNode(null)} changed={load} />
    </div>
  );
}

/** Health checks, grouped by where they run, beside the latest alarm events. */
function ChecksAndEvents({ fleet }: { fleet: InstanceFleet }) {
  const list = checks(fleet);
  const ev = events(fleet);
  const group = (g: Check["group"], title: string, note: string) => (
    <>
      <div className="flex items-baseline gap-2 border-b border-line bg-surface-2 px-4 py-2">
        <span className="text-xs font-semibold uppercase tracking-wide text-faint">{title}</span>
        <span className="text-s text-faint">{note}</span>
      </div>
      {list.filter((c) => c.group === g).map((c) => (
        <div key={c.name} className="grid grid-cols-[120px_140px_minmax(0,1fr)] items-center gap-3 border-b border-line px-4 py-2.5 last:border-b-0" data-testid="instance-check">
          <StatePill state={c.state} label={c.word} />
          <span className="font-semibold">{c.name}</span>
          <span className="truncate text-s text-dim">{c.detail}</span>
        </div>
      ))}
    </>
  );
  return (
    <div className="grid gap-4 lg:grid-cols-[minmax(0,1.6fr)_minmax(0,1fr)]">
      <section className="flex min-w-0 flex-col gap-2.5">
        <SectionHead note={checksLine(list)}>Checks</SectionHead>
        <div className="overflow-hidden rounded-l border border-line bg-surface-1" data-testid="instance-checks">
          {group("cluster", "Quark Cluster", "Shared by every org's runtimes")}
          {group("cloud", "Quark Cloud", "Sign-in, orgs, releases")}
        </div>
      </section>
      <section className="flex min-w-0 flex-col gap-2.5">
        <SectionHead>Recent events</SectionHead>
        <div className="flex flex-col gap-3 rounded-l border border-line bg-surface-1 px-4 py-3.5" data-testid="instance-events">
          {ev.length === 0 ? <span className="text-s text-dim">Nothing has happened in the last 7 days.</span>
            : ev.map((e, i) => (
              <div key={i} className="grid grid-cols-[88px_12px_minmax(0,1fr)] items-start gap-2.5">
                <span className="text-s text-faint tabular-nums">{clock(e.at)}</span>
                <span className="mt-1"><StatusDot tone={e.tone} /></span>
                <span className="flex min-w-0 flex-col"><span className="truncate">{e.text}</span><span className="truncate text-s text-dim">{e.sub}</span></span>
              </div>
            ))}
        </div>
      </section>
    </div>
  );
}

function NodesTable({ fleet, open }: { fleet: InstanceFleet; open: (n: string) => void }) {
  const th = fleet.thresholds;
  return (
    <Table label="Nodes" testid="instance-nodes" head={[{ label: "Node" }, { label: "State" }, { label: "CPU" }, { label: "Memory" }, { label: "Disk" }, { label: "Holds" }]}
      empty={fleet.nodes.length === 0 ? <EmptyState title={fleet.metrics.ok ? "No nodes" : "No metrics"}>
        {fleet.metrics.ok ? "When every runtime sleeps the cluster may scale to none." : metricsNote(fleet)}</EmptyState> : undefined}>
      {fleet.nodes.map((n) => {
        const s = nodeWord(n, th.crit);
        return (
          <tr key={n.name} data-testid="instance-node">
            <Td grow>
              <button type="button" onClick={() => open(n.name)} className="max-w-full cursor-pointer truncate border-0 bg-transparent p-0 text-left font-mono text-s text-link hover:underline">{n.name}</button>
              <div className="truncate text-s text-faint">{[n.instance_type, n.zone].filter(Boolean).join(" · ")}</div>
            </Td>
            <Td><StatePill state={s.state} label={s.word} /></Td>
            <Td className="w-[150px]"><Meter percent={n.cpu.percent} label={`CPU, ${n.name}`} warnAt={th.warn} critAt={th.crit} compact /></Td>
            <Td className="w-[150px]"><Meter percent={n.memory.percent} label={`Memory, ${n.name}`} warnAt={th.warn} critAt={th.crit} compact /></Td>
            <Td className="w-[150px]"><Meter percent={n.disk.percent} label={`Disk, ${n.name}`} warnAt={th.warn} critAt={th.crit} compact /></Td>
            <Td className="text-s text-dim">{holds(n, fleet)}</Td>
          </tr>
        );
      })}
    </Table>
  );
}

const WINDOWS: { value: HistoryWindow; label: string }[] = [{ value: "1h", label: "1h" }, { value: "24h", label: "24h" }, { value: "7d", label: "7d" }];
const WINDOW_FROM: Record<HistoryWindow, string> = { "1h": "1 hour ago", "24h": "24 hours ago", "7d": "7 days ago" };

/** CPU, memory and disk over time, of one node or of all. */
function History({ node, thresholds }: { node: string | null; thresholds: { warn: number; crit: number } }) {
  const [win, setWin] = useState<HistoryWindow>("24h");
  const [h, setH] = useState<InstanceHistory | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    setH(null); setErr(null);
    api.instanceHistory(node, win).then((v) => { if (live) setH(v); }, (e) => { if (live) setErr(e instanceof Error ? e.message : String(e)); });
    return () => { live = false; };
  }, [node, win]);
  const s = h?.series ?? {};
  const last = (k: string) => [...(s[k] ?? [])].reverse().find((v) => v != null) ?? null;
  const first = (k: string) => (s[k] ?? []).find((v) => v != null) ?? null;
  const said = h ? `memory ${pct(first("memory"))} to ${pct(last("memory"))}, CPU now ${pct(last("cpu"))}, disk now ${pct(last("disk"))}` : "";
  return (
    <section className="flex min-w-0 flex-col gap-2.5" data-testid="instance-history">
      <SectionHead right={<SegmentedControl size="sm" label="Time window" value={win} onChange={setWin} segments={WINDOWS} />}>
        {win === "1h" ? "Last hour" : win === "24h" ? "Last 24 hours" : "Last 7 days"}
      </SectionHead>
      <div className="flex flex-col gap-2 rounded-l border border-line bg-surface-1 px-4 py-3.5">
        {err ? <span className="text-s text-dim">{err}</span>
          : !h ? <span className="text-s text-dim">Loading…</span>
          : <LineChart threshold={thresholds.crit} from={WINDOW_FROM[win]} to="now" label={`CPU, memory and disk use, ${WINDOW_FROM[win]} to now: ${said}`}
              series={[{ label: "CPU", color: "var(--blue)", points: s.cpu ?? [] }, { label: "Memory", color: "var(--yellow)", points: s.memory ?? [] }, { label: "Disk", color: "var(--text-dim)", points: s.disk ?? [] }]} />}
      </div>
    </section>
  );
}

// ---- Node drawer ------------------------------------------------------------------------------

function NodeDrawer({ fleet, name, close, changed }: { fleet: InstanceFleet; name: string | null; close: () => void; changed: () => Promise<void> }) {
  const toast = useToast();
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const n = fleet.nodes.find((x) => x.name === name) ?? null;
  const orgName = new Map(fleet.orgs.map((o) => [o.id, o.name]));
  const rts = new Map(fleet.orgs.flatMap((o) => o.runtimes.map((r) => [r.id, { r, org: o }] as const)));
  const th = fleet.thresholds;
  const act = n && wakeAction(n);
  const allow = async () => {
    if (!n) return;
    setBusy(true);
    try { await api.holdNode(n.name, false); await changed(); toast(`Runtimes can wake on ${n.name} again`); }
    catch (e) { toast(e instanceof Error ? e.message : String(e)); } finally { setBusy(false); }
  };
  const nodeAlarms = n ? fleet.alarms.filter((a) => a.node === n.name) : [];
  return (
    <Drawer open={!!n} onOpenChange={(o) => { if (!o) close(); }} kicker="Node" title={n?.name ?? ""} testid="instance-node-drawer" width={480}
      footer={act === "stop" ? <Button onClick={() => setAsking(true)} data-testid="node-stop-wakes">Stop new wakes here</Button>
        : act === "allow" ? <Button disabled={busy} onClick={() => void allow()} data-testid="node-allow-wakes">{busy ? "Allowing…" : "Allow new wakes"}</Button> : undefined}>
      {n && (
        <div className="flex flex-col gap-4">
          {n.held && <Banner title="No new wakes here.">{`${n.held.by || "An instance admin"} stopped them ${clock(n.held.since)}. What runs here stays until it sleeps, then wakes on another node.`}</Banner>}
          <Facts rows={[
            ["Type", [n.instance_type, n.memory.total ? `${Math.round(n.cpu.total ?? 0)} cores · ${bytes(n.memory.total)}` : null].filter(Boolean).join(" · ") || "—"],
            ["Zone", n.zone || "—"],
            ...(n.pool ? [["Pool", n.pool] as [string, React.ReactNode]] : []),
            ["Up for", n.created ? lasted(new Date(n.created * 1000).toISOString()) : "—"],
            ["State", <StatePill key="s" {...(() => { const s = nodeWord(n, th.crit); return { state: s.state, label: s.word }; })()} />],
          ]} />
          <div className="grid grid-cols-3 gap-3">
            {(["cpu", "memory", "disk"] as const).map((k) => (
              <div key={k} className="flex min-w-0 flex-col gap-1 text-s text-dim">{k === "cpu" ? "CPU" : k === "memory" ? "Memory" : "Disk"}
                <Meter percent={n[k].percent} label={`${k}, ${n.name}`} warnAt={th.warn} critAt={th.crit} compact /></div>
            ))}
          </div>
          {nodeAlarms.length > 0 && (
            <section className="flex flex-col gap-2">
              <h3 className="m-0 text-control font-semibold">Alarms</h3>
              <div className="rounded-l border border-line">{nodeAlarms.map((a) => <AlarmRow key={a.id} state={a.state} title={a.title} note={alarmNote(a)} since={alarmWhen(a)} />)}</div>
            </section>
          )}
          <section className="flex flex-col gap-2">
            <h3 className="m-0 text-control font-semibold">What runs here</h3>
            <div className="flex flex-col rounded-l border border-line" data-testid="instance-node-holds">
              {n.runtimes.map((id) => {
                const x = rts.get(id);
                if (!x) return null;
                return (
                  <div key={id} className="flex items-center gap-2.5 border-t border-line px-3 py-2 first:border-t-0">
                    <PersonMark name={runtimeName(x.r)} login={x.r.owner?.login} avatarUrl={x.r.owner?.avatar_url} size={24} />
                    <span className="flex min-w-0 flex-1 flex-col"><span className="truncate">{runtimeName(x.r)}'s runtime</span><span className="truncate text-s text-faint">{x.org.name}</span></span>
                    <span className="text-s text-dim tabular-nums">{bytes(x.r.memory_bytes)}</span>
                  </div>
                );
              })}
              {n.by_org.filter((b) => b.org === "other" && b.memory_bytes > 0).map((b) => (
                <div key="other" className="flex items-center gap-2.5 border-t border-line px-3 py-2 first:border-t-0">
                  <span className="flex min-w-0 flex-1 flex-col"><span>Other workspaces</span><span className="text-s text-faint">Not an org's runtime</span></span>
                  <span className="text-s text-dim tabular-nums">{bytes(b.memory_bytes)}</span>
                </div>
              ))}
              <div className="flex items-center gap-2.5 border-t border-line px-3 py-2 first:border-t-0">
                <span className="flex min-w-0 flex-1 flex-col"><span>System</span><span className="text-s text-faint">Kubernetes, the Quark Cluster's own services</span></span>
                <span className="text-s text-dim tabular-nums">{bytes(n.system_bytes)}</span>
              </div>
            </div>
            {n.by_org.some((b) => b.memory_bytes > 0) && <div className="flex flex-wrap gap-1.5">{n.by_org.filter((b) => b.memory_bytes > 0).map((b) => <GroupChip key={b.org} group={orgGroups(fleet.orgs).get(b.org) ?? 5}>{orgName.get(b.org) ?? "Other"}</GroupChip>)}</div>}
          </section>
          {fleet.metrics.ok && <History node={n.name} thresholds={th} />}
          <Dialog open={asking} onOpenChange={setAsking} title={`Stop new wakes on ${n.name}?`} keep="Keep it open" action="Stop new wakes" running="Stopping…" testid="node-stop-dialog"
            consequences={[
              "What runs here now keeps running until it sleeps.",
              onlyWakeNode(n, fleet.nodes) ? "No other node takes wakes right now: runtimes and worker hosts that sleep can't wake until one does, or you allow them here again." : "The next wake goes to another node.",
              "It stays so until an instance admin allows new wakes again.",
            ]}
            onAction={async () => { await api.holdNode(n.name, true); await changed(); toast(`No new wakes on ${n.name}`); }} />
        </div>
      )}
    </Drawer>
  );
}

// ---- Fleet ------------------------------------------------------------------------------------

type FleetView = "org" | "node";

type LinkProps = { href: string; onClick: (e: React.MouseEvent) => void };

export function InstanceFleetPage({ runtime }: { runtime: (id: string) => LinkProps }) {
  const { fleet, err, loading, load } = useInstanceFleet();
  const [view, setView] = useState<FleetView>(() => (new URLSearchParams(location.search).get("view") === "node" ? "node" : "org"));
  const [node, setNode] = useState<string | null>(null);
  useEffect(() => {
    const u = new URL(location.href);
    if (view === "node") u.searchParams.set("view", "node"); else u.searchParams.delete("view");
    history.replaceState(null, "", u.pathname + u.search);
  }, [view]);
  if (!fleet) return <Loading err={err} load={() => void load()} what="The fleet" />;
  const t = fleet.totals;
  return (
    <div className="flex w-full max-w-[1200px] flex-col gap-4" data-testid="instance-fleet">
      <PageHead title="Fleet" sub="Where every org's projects, runtimes and worker hosts run, and how each is doing." action={<Updated fleet={fleet} loading={loading} load={() => void load()} />} />
      {err && <Banner tone="danger" title="The last refresh didn't work.">{err}</Banner>}
      <div className="grid grid-cols-[repeat(auto-fill,minmax(170px,1fr))] gap-3">
        <StatTile label="Orgs" value={String(t.orgs)} context={`${t.people} people`} />
        <StatTile label="Projects" value={String(t.projects)} context={`in ${t.runtimes} runtimes`} />
        <StatTile label="Runtimes" value={`${t.runtimes_awake} awake`} context={`${t.runtimes - t.runtimes_awake} asleep or stopped`} />
        <StatTile label="Worker hosts" value={String(t.worker_hosts)} context={`${t.worker_hosts_awake} awake`} />
        <StatTile label="Nodes" value={`${t.nodes_ready} of ${t.nodes}`} context="ready" />
      </div>
      <div className="w-fit">
        <SegmentedControl label="Show the fleet" value={view} onChange={setView} testid="instance-fleet-view"
          segments={[{ value: "org", label: "By org" }, { value: "node", label: "By node" }]} />
      </div>
      {view === "org" ? <FleetByOrg fleet={fleet} openNode={setNode} runtime={runtime} reload={load} /> : <FleetByNode fleet={fleet} open={setNode} />}
      <p className="m-0 text-s text-dim">A runtime is one person's, and holds all their projects in the org. Instance admins see names, states and resource use, never project content, transcripts or code.</p>
      <NodeDrawer fleet={fleet} name={node} close={() => setNode(null)} changed={load} />
    </div>
  );
}

function FleetByOrg({ fleet, openNode, runtime, reload }: { fleet: InstanceFleet; openNode: (n: string) => void; runtime: (id: string) => LinkProps; reload: () => Promise<void> }) {
  const toast = useToast();
  const [q, setQ] = useState("");
  const [onlyTrouble, setOnlyTrouble] = useState(false);
  const [onlyAwake, setOnlyAwake] = useState(false);
  const [shut, setShut] = useState<Set<string>>(new Set());
  const [remove, setRemove] = useState<{ r: InstanceRuntime; org: InstanceOrg } | null>(null);
  const [typed, setTyped] = useState("");
  useEffect(() => { setTyped(""); }, [remove?.r.id]);
  const bad = useMemo(() => troubled(fleet), [fleet]);
  const toggle = (id: string) => setShut((s) => { const n = new Set(s); if (n.has(id)) n.delete(id); else n.add(id); return n; });
  const searching = q.trim() !== "";
  const rows: React.ReactNode[] = [];
  const keep = (o: InstanceOrg) => o.runtimes.filter((r) =>
    (!onlyTrouble || bad.runtimes.has(r.id)) && (!onlyAwake || r.state === "running")
    && (matches(q, o.name, o.slug) || matches(q, runtimeName(r), r.owner?.login) || r.projects.some((p) => matches(q, p.name))));
  for (const o of fleet.orgs) {
    const rts = keep(o);
    if ((onlyTrouble || onlyAwake || searching) && rts.length === 0 && !(searching && matches(q, o.name) && !onlyTrouble && !onlyAwake)) continue;
    const open = searching || !shut.has(o.id);
    const repairing = fleet.alarms.filter((a) => a.org === o.id && counted(a) && a.state !== "done");
    const awake = o.runtimes.filter((r) => r.state === "running").length;
    rows.push(
      <tr key={o.id} data-testid="fleet-org">
        <Td grow><TreeCell depth={0} strong expanded={o.runtimes.length ? open : undefined} onToggle={() => toggle(o.id)} name={o.name}
          sub={`${o.people} ${o.people === 1 ? "person" : "people"} · ${o.runtimes.reduce((n, r) => n + r.projects.length, 0)} projects`} /></Td>
        <Td className="text-s text-dim">Org</Td>
        <Td>{repairing.length
          ? <StatePill state={repairing.some((a) => a.state === "needs") ? "needs" : "busy"} label={repairing.some((a) => a.state === "needs") ? "Needs you" : `${repairing.length} repairing`} />
          : <StatePill state="done" label={awake ? `${awake} awake` : "Healthy"} />}</Td>
        <Td />
        <Td right className="text-s tabular-nums text-dim">{o.memory_bytes ? bytes(o.memory_bytes) : "—"}</Td>
      </tr>,
    );
    if (!open) continue;
    for (const r of rts) {
      const s = runtimeWord(r);
      const ropen = searching || !shut.has(r.id);
      const hosts = r.worker_hosts ?? [];
      rows.push(
        <tr key={r.id} data-testid="fleet-runtime">
          <Td grow><TreeCell depth={1} expanded={hosts.length ? ropen : undefined} onToggle={() => toggle(r.id)}
            name={<span className="flex min-w-0 items-center gap-2"><PersonMark name={runtimeName(r)} login={r.owner?.login} avatarUrl={r.owner?.avatar_url} size={18} />{r.status === "deleting"
              ? <span className="truncate" data-testid="fleet-runtime-link">{runtimeName(r)}</span>
              : <a {...runtime(r.id)} className="truncate text-link" data-testid="fleet-runtime-link">{runtimeName(r)}</a>}</span>}
            sub={r.status === "deleting" ? deletingNote(r) : `${r.workers_running ? `${r.workers_running} ${r.workers_running === 1 ? "worker" : "workers"} at work · ` : ""}${r.projects.length ? `Projects: ${r.projects.map((p) => p.name).join(", ")}` : "No projects yet"}`} /></Td>
          <Td className="text-s text-dim">Runtime</Td>
          <Td>
            <span className="flex flex-col items-start gap-1.5"><StatePill state={s.state} label={s.word} />
              {canRemoveAnyway(r) && <Button kind="danger" onClick={() => setRemove({ r, org: o })} data-testid="fleet-remove-anyway">Remove from Quark Cloud anyway</Button>}
            </span>
          </Td>
          <Td className="font-mono text-s text-dim">{r.nodes.length ? [...new Set(r.nodes)].map((n) => (
            <button key={n} type="button" onClick={() => openNode(n)} className="mr-1 cursor-pointer border-0 bg-transparent p-0 font-mono text-s text-link hover:underline">{n}</button>)) : "—"}</Td>
          <Td right className="text-s tabular-nums text-dim">{bytes(r.memory_bytes)}</Td>
        </tr>,
      );
      if (!ropen) continue;
      for (const h of hosts) {
        const hs = hostWord(h.state);
        rows.push(
          <tr key={`${r.id}/${h.name}`} data-testid="fleet-host">
            <Td grow><TreeCell depth={2} name={`Worker host ${h.name}`} /></Td>
            <Td className="text-s text-dim">Worker host</Td>
            <Td><StatePill state={hs.state} label={hs.word} /></Td>
            <Td className="font-mono text-s text-dim">{h.node ? <button type="button" onClick={() => openNode(h.node!)} className="cursor-pointer border-0 bg-transparent p-0 font-mono text-s text-link hover:underline">{h.node}</button> : "—"}</Td><Td />
          </tr>,
        );
      }
    }
  }
  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2.5">
        <div className="w-[300px]"><SearchBox value={q} onChange={setQ} label="Find in the fleet" placeholder="Find an org, person or project" testid="fleet-search" /></div>
        <FilterChip label="Needs attention" count={bad.runtimes.size} selected={onlyTrouble} onClick={() => setOnlyTrouble((v) => !v)} testid="fleet-trouble" />
        <FilterChip label="Awake only" selected={onlyAwake} onClick={() => setOnlyAwake((v) => !v)} testid="fleet-awake" />
      </div>
      <Table label="Fleet by org" testid="fleet-tree" head={[{ label: "Name" }, { label: "Kind" }, { label: "State" }, { label: "Node" }, { label: "Memory", className: "text-right" }]}
        empty={rows.length === 0 ? <EmptyState title={fleet.orgs.length ? "Nothing matches" : "No orgs yet"}>{fleet.orgs.length ? "Clear the search or the filters." : "Orgs show here once someone creates one."}</EmptyState> : undefined}>
        {rows}
      </Table>
      <Dialog open={!!remove} onOpenChange={(o) => { if (!o) setRemove(null); }} danger form noCapture testid="remove-anyway"
        title={remove ? `Remove ${runtimeName(remove.r)}'s runtime from Quark Cloud anyway?` : ""}
        keep="Keep it" action="Remove from Quark Cloud" running="Removing…" canAct={!!remove && typed === remove.r.id}
        consequences={["What may be left in the cloud account: the coordinator host, worker hosts, the Projects' encrypted secrets, the saved state and the Cluster's key."]}
        onAction={async () => {
          if (!remove) return;
          try { await api.removeClusterAnyway(remove.org.id, remove.r.id, typed); }
          catch (e) {
            if (e instanceof ApiError && (e.code === "not_deleting" || e.status === 404)) {
              setRemove(null); await reload(); toast("That runtime is no longer being deleted."); return;
            }
            if (e instanceof ApiError && e.code === "confirm_mismatch") throw new Error("That isn't the Cluster's id. Type it exactly as shown.");
            if (e instanceof ApiError && e.code === "delete_not_attempted") throw new Error("No try to delete it has failed yet, so it can't be removed this way.");
            if (e instanceof ApiError && e.status === 403) throw new Error("Only a Quark Cloud administrator can do this.");
            throw e;
          }
          setRemove(null); await reload(); toast(`${runtimeName(remove.r)}'s runtime was removed from Quark Cloud`);
        }}>
        {remove && (
          <div className="flex flex-col gap-3 ph-no-capture">
            <p className="m-0">This is {runtimeName(remove.r)}'s runtime, in {remove.org.name}. Quark Cloud then forgets it, and this cannot be undone.</p>
            <p className="m-0">Quark Cloud does not try again: what is left has to be removed by hand. If its org is being deleted and this is its last runtime, the org is deleted too.</p>
            <div>
              <span className="mb-1.5 block text-s text-dim">Cluster id</span>
              <CopyField label="Cluster id" value={remove.r.id} testid="remove-anyway-id" />
            </div>
            <Field label={`Type the Cluster id exactly`}>
              <TextInput value={typed} mono autoComplete="off" spellCheck={false} className="ph-no-capture" data-testid="remove-anyway-typed" onChange={(e) => setTyped(e.target.value)} />
            </Field>
          </div>
        )}
      </Dialog>
    </div>
  );
}

function FleetByNode({ fleet, open }: { fleet: InstanceFleet; open: (n: string) => void }) {
  const groups = orgGroups(fleet.orgs);
  const orgName = new Map(fleet.orgs.map((o) => [o.id, o.name]));
  const th = fleet.thresholds;
  const present = new Set(fleet.nodes.flatMap((n) => n.by_org.filter((b) => b.memory_bytes > 0).map((b) => b.org)));
  if (!fleet.nodes.length) {
    return <EmptyState title={fleet.metrics.ok ? "No nodes" : "No metrics"}>{fleet.metrics.ok ? "When every runtime sleeps the cluster may scale to none." : metricsNote(fleet)}</EmptyState>;
  }
  return (
    <div className="flex flex-col gap-3">
      {!fleet.metrics.ok && <p className="m-0 text-s text-dim">{metricsNote(fleet)}</p>}
      <div className="flex flex-wrap gap-1.5" aria-label="Colours">
        {fleet.orgs.filter((o) => present.has(o.id)).map((o) => <GroupChip key={o.id} group={groups.get(o.id) ?? 0}>{o.name}</GroupChip>)}
        {present.has("other") && <GroupChip group={5}>Other workspaces</GroupChip>}
        <span className="self-center text-s text-dim">Grey track: free or system</span>
      </div>
      <div className="grid gap-3.5 md:grid-cols-2 xl:grid-cols-3" data-testid="fleet-nodes">
        {fleet.nodes.map((n: InstanceNode) => {
          const s = nodeWord(n, th.crit);
          const segments: StackSegment[] = n.by_org.filter((b) => b.percent).map((b) => ({
            label: orgName.get(b.org) ?? "Other", percent: b.percent ?? 0, group: groups.get(b.org) ?? 5, detail: `${orgName.get(b.org) ?? "Other workspaces"}: ${bytes(b.memory_bytes)}`,
          }));
          if (n.system_percent) segments.push({ label: "System", percent: n.system_percent, group: 5, detail: `System: ${bytes(n.system_bytes)}` });
          const crit = (n.memory.percent ?? 0) >= th.crit;
          return (
            <NodeCard key={n.name} testid="fleet-node" name={n.name} sub={[n.instance_type, n.zone].filter(Boolean).join(" · ")}
              state={<StatePill state={s.state} label={s.word} />} segments={segments} memory={n.memory.percent} cpu={n.cpu.percent} disk={n.disk.percent}
              warn={s.state !== "done" && s.state !== "idle"} onOpen={() => open(n.name)}
              note={crit ? "New wakes go to other nodes until memory falls below 80%." : n.ready === false ? "Nothing new is placed here." : n.held ? `${n.held.by || "An instance admin"} stopped new wakes ${clock(n.held.since)}.` : undefined}
              chips={<span className="text-s text-dim">{holds(n, fleet)}</span>} />
          );
        })}
      </div>
    </div>
  );
}

// ---- Alarms -----------------------------------------------------------------------------------

const RULES: [string, string, string][] = [
  ["A worker host crashes, gets stuck or loses its link", "Its runtime repairs it: back to its last saved state, then a fresh host", "The runtime's owner sees it first; you, if it isn't fixed in 35 minutes"],
  ["A runtime can't wake or stops reporting", "Quark keeps trying, and puts it to sleep and wakes it again", "The owner sees it waking; you, after 15 to 30 minutes"],
  ["A node's memory is above 90%", "New wakes go to other nodes; the autoscaler adds a node", "You, if it lasts 30 minutes"],
  ["Pods wait for a node with room", "The autoscaler adds a node", "You, after 10 minutes (often a cloud quota)"],
  ["A node isn't ready", "Nothing new goes there; the autoscaler replaces it", "You, after 15 minutes"],
  ["Disk above 90%, metrics or the Quark Cluster not answering", "Nothing can be automated", "You, at once"],
];

export function InstanceAlarms() {
  const { fleet, err, loading, load } = useInstanceFleet();
  const [sel, setSel] = useState<string | null>(null);
  if (!fleet) return <Loading err={err} load={() => void load()} what="Alarms" />;
  const all = sortAlarms(fleet.alarms);
  const needs = all.filter((a) => a.state === "needs"), busy = all.filter((a) => a.state === "busy"), watch = all.filter((a) => a.state === "warn");
  const pick = [...all, ...fleet.repaired].find((a) => a.id === sel && (a.state !== "done" || a.cleared_at)) ?? null;
  const list = (items: InstanceAlarm[], empty: string, testid: string) => (
    <div className="rounded-l border border-line bg-surface-1" data-testid={testid}>
      {items.length === 0 ? <p className="m-0 px-4 py-3 text-s text-dim">{empty}</p>
        : items.map((a) => <AlarmRow key={a.id + (a.cleared_at ?? "")} testid="instance-alarm" state={a.state} title={a.title} where={a.place}
            note={alarmNote(a)} since={alarmWhen(a)} selected={sel === a.id} onOpen={() => setSel(a.id)} />)}
    </div>
  );
  return (
    <div className="flex w-full max-w-[1100px] flex-col gap-5" data-testid="instance-alarms">
      <PageHead title="Alarms" sub="Repairs run by themselves. You are asked only when automation can't fix something." action={<Updated fleet={fleet} loading={loading} load={() => void load()} />} />
      {err && <Banner tone="danger" title="The last refresh didn't work.">{err}</Banner>}
      <section className="flex flex-col gap-2.5"><SectionHead count={needs.filter(counted).length}>Needs you</SectionHead>{list(needs, "Nothing needs you.", "alarms-needs")}</section>
      <section className="flex flex-col gap-2.5"><SectionHead note="Nothing to do. Each one comes to you only if it misses its deadline.">Repairing by itself</SectionHead>{list(busy, "Nothing is being repaired.", "alarms-busy")}</section>
      <section className="flex flex-col gap-2.5"><SectionHead note="Over a threshold, not failing.">Watching</SectionHead>{list(watch, "Nothing is being watched.", "alarms-warn")}</section>
      <section className="flex flex-col gap-2.5"><SectionHead count={fleet.repaired.length} note="Cleared in the last day.">Repaired</SectionHead>{list(fleet.repaired, "Nothing was repaired in the last day.", "alarms-done")}</section>
      <section className="flex flex-col gap-2.5">
        <SectionHead>Who handles what</SectionHead>
        <Table label="Who handles what" head={[{ label: "Problem" }, { label: "What happens by itself" }, { label: "Who is asked" }]}>
          {RULES.map(([a, b, c]) => <tr key={a}><Td className="whitespace-normal">{a}</Td><Td className="whitespace-normal text-s text-dim">{b}</Td><Td className="whitespace-normal text-s text-dim">{c}</Td></tr>)}
        </Table>
      </section>
      <AlarmDrawer alarm={pick} close={() => setSel(null)} changed={() => void load()} />
    </div>
  );
}

function AlarmDrawer({ alarm, close, changed }: { alarm: InstanceAlarm | null; close: () => void; changed: () => void }) {
  const toast = useToast();
  const [busy, setBusy] = useState(false);
  const snooze = async (hours: number | null) => {
    if (!alarm) return;
    setBusy(true);
    try {
      await api.snoozeAlarm(alarm.id, hours);
      toast(hours ? `Snoozed for ${hours === 1 ? "an hour" : `${hours} hours`}.` : "Alarm counts again.");
      changed();
    } catch (e) { toast(e instanceof Error ? e.message : String(e)); } finally { setBusy(false); }
  };
  return (
    <Drawer open={!!alarm} onOpenChange={(o) => { if (!o) close(); }} kicker={alarm ? { needs: "Needs you", busy: "Repairing", warn: "Watching", done: "Repaired" }[alarm.state] : ""}
      title={alarm?.title ?? ""} testid="instance-alarm-drawer"
      footer={alarm && alarm.state !== "done" ? (
        <div className="flex flex-wrap gap-2">
          {alarm.snoozed_until
            ? <Button disabled={busy} onClick={() => void snooze(null)} data-testid="alarm-unsnooze">Stop snoozing</Button>
            : <><Button disabled={busy} onClick={() => void snooze(1)} data-testid="alarm-snooze">Snooze 1 hour</Button><Button disabled={busy} onClick={() => void snooze(24)}>Snooze 1 day</Button></>}
          {alarm.link && <a className={buttonClass("primary")} href={alarm.link} target="_blank" rel="noreferrer">Fix it <Icon name="open" size={14} /></a>}
        </div>) : undefined}>
      {alarm && (
        <div className="flex flex-col gap-4">
          <p className="m-0 text-fg">{alarm.note}</p>
          <Facts rows={[
            ["Where", alarm.place || "—"],
            ["Who was told", alarm.told === "owner" ? "The runtime's owner, in their Project" : "Only instance admins"],
            ["Since", alarm.since ? `${clock(alarm.since)} (${lasted(alarm.since)})` : "—"],
            ...(alarm.escalates_at && alarm.state === "busy" ? [["Comes to you", clock(alarm.escalates_at)] as [string, React.ReactNode]] : []),
            ...(alarm.cleared_at ? [["Repaired", clock(alarm.cleared_at)] as [string, React.ReactNode]] : []),
            ...(alarm.snoozed_until ? [["Snoozed until", clock(alarm.snoozed_until)] as [string, React.ReactNode]] : []),
          ]} />
          <p className="m-0 text-s text-dim">The alarm clears by itself once the problem is gone.</p>
        </div>
      )}
    </Drawer>
  );
}

/** The worst open alarm, for the org nav's foot: deployment admins see it from any page. */
export function useAlarmCounts(enabled: boolean) {
  const [counts, setCounts] = useState<import("./api").AlarmCounts | null>(null);
  useEffect(() => {
    if (!enabled) return;
    let live = true;
    const get = () => api.instanceAlarms().then((v) => { if (live) setCounts(v.alarm_counts); }, () => {});
    void get();
    const t = setInterval(() => { if (!document.hidden) void get(); }, 60_000);
    const fresh = (e: Event) => setCounts((e as CustomEvent<import("./api").AlarmCounts>).detail);
    addEventListener(ALARMS_EVENT, fresh);
    return () => { live = false; clearInterval(t); removeEventListener(ALARMS_EVENT, fresh); };
  }, [enabled]);
  return counts;
}
