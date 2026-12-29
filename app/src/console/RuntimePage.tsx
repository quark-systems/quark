// Console: one runtime in the fleet, for instance admins (/console/instance/fleet/<runtime>). As a map:
// a column for the runtime and each of its worker hosts, a chip for each coordinator and worker, and
// lines from a project's coordinator to its workers; or the same as a tree. The runtime reports its
// workers with each heartbeat, so the map is at most a minute behind. Names, states and use only.
import React, { useCallback, useEffect, useRef, useState } from "react";
import {
  AlarmRow, Banner, Button, Dialog, Drawer, EmptyState, Facts, Field, FilterChip, GroupChip, HostColumn, Icon, MapLinks, Meter, QuarkLoader, SectionLabel, SegmentedControl, Select,
  StackBar, StatePill, StatTile, StatusDot, TreeCell, WorkerChip, mapHeight, mapWidth, meterLevel, useToast,
} from "../ui";
import { api, ApiError, type InstanceAlarm, type RuntimeMap, type RuntimeMemory } from "./api";
import { alarmNote, alarmWhen, bytes, clock, lasted, runtimeName, runtimeWord } from "./instanceModel";
import { Table, Td } from "./kit";
import { columns, links, memoryByProject, memoryChoices, summary, upNext, type MapColumn } from "./runtimeMap";

const REFRESH_MS = 30_000;
type View = "map" | "tree";

export function RuntimePage({ id, fleet, leave }: { id: string; fleet: { href: string; onClick: (e: React.MouseEvent) => void }; leave: () => void }) {
  const [map, setMap] = useState<RuntimeMap | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [view, setView] = useState<View>(() => (new URLSearchParams(location.search).get("view") === "tree" ? "tree" : "map"));
  const [project, setProject] = useState<string | null>(null);
  const [host, setHost] = useState<string | null>(null);
  const toast = useToast();
  const mapRef = useRef<RuntimeMap | null>(null);
  mapRef.current = map;
  const goneRef = useRef(false);
  // A generation, not a flag: StrictMode's first cleanup is not a real
  // unmount, so only an answer from the current generation may act.
  const genRef = useRef(0);
  useEffect(() => { genRef.current += 1; return () => { genRef.current += 1; }; }, []);
  const leaveRef = useRef(leave);
  leaveRef.current = leave;
  const load = useCallback(async () => {
    const gen = genRef.current;
    const alive = () => gen === genRef.current;
    try {
      const next = await api.instanceRuntime(id);
      if (!alive()) return;
      setMap(next); setErr(null);
    } catch (e) {
      if (!alive()) return;
      // A 404 is Quark Cloud's clear answer that this runtime does not
      // exist, but only a runtime this page has shown can be "deleted";
      // a first-load 404 is an old or mistyped address, kept as an error.
      if (e instanceof ApiError && e.status === 404 && mapRef.current && !goneRef.current) {
        goneRef.current = true;
        toast(`${runtimeName(mapRef.current)}'s runtime is deleted.`);
        leaveRef.current();
        return;
      }
      setErr(e instanceof Error ? e.message : String(e));
    }
  }, [id, toast]);
  useEffect(() => {
    void load();
    const t = setInterval(() => { if (!document.hidden) void load(); }, REFRESH_MS);
    return () => clearInterval(t);
  }, [load]);
  useEffect(() => {
    const u = new URL(location.href);
    if (view === "tree") u.searchParams.set("view", "tree"); else u.searchParams.delete("view");
    history.replaceState(null, "", u.pathname + u.search);
  }, [view]);

  const back = <a {...fleet} className="text-link" data-testid="runtime-fleet">Fleet</a>;
  if (!map) {
    return err
      ? <div className="flex flex-col gap-3"><span className="text-s">{back}</span><Banner tone="danger" title="The runtime didn't load." action={<Button onClick={() => void load()}>Try again</Button>}>{err}</Banner></div>
      : <div className="grid flex-1 place-items-center"><QuarkLoader compact title="Loading the runtime" /></div>;
  }
  const s = runtimeWord(map);
  const picked = project && map.projects.some((p) => p.id === project) ? project : null;
  const cols = columns(map, s, picked);
  const name = runtimeName(map);
  const awake = map.state === "running";
  const more = map.workers_total - map.workers.length;
  return (
    <div className="flex w-full max-w-[1200px] flex-col gap-4" data-testid="instance-runtime">
      <div className="flex flex-wrap items-start gap-3">
        <div className="flex min-w-0 flex-1 flex-col gap-1">
          <nav aria-label="Where this is" className="flex min-w-0 items-center gap-1.5 text-s text-faint">
            {back}<Icon name="chevron-right" size={12} />{map.org && <><span className="truncate">{map.org.name}</span><Icon name="chevron-right" size={12} /></>}<span className="truncate text-fg">{name}</span>
          </nav>
          <div className="flex min-w-0 items-center gap-2.5">
            <h1 className="m-0 min-w-0 truncate font-sans text-title font-semibold" title={`${name}'s runtime`}>{name}'s runtime</h1>
            <StatePill state={s.state} label={s.word} testid="runtime-state" />
          </div>
          <span className="text-s text-dim" data-testid="runtime-summary">{summary(map)}{map.version ? ` · ${map.version}` : ""}</span>
        </div>
        <SegmentedControl label="Show the runtime" value={view} onChange={setView} testid="runtime-view" segments={[{ value: "tree", label: "Tree" }, { value: "map", label: "Map" }]} />
      </div>
      {err && <Banner tone="danger" title="The last refresh didn't work.">{err}</Banner>}
      {map.status === "deleting"
        ? <Banner tone="info" title="This runtime is being deleted." testid="runtime-deleting" />
        : map.wake_error && <Banner tone="danger" title="This runtime can't wake.">{map.wake_error}</Banner>}
      {!map.reported_at
        ? <Banner title="Its workers aren't known yet.">{awake ? "This runtime hasn't reported them. One on an older release does once it is upgraded." : "It reports them once it wakes on a current release."}</Banner>
        : !awake && <Banner title={`${s.word}. This is what it last reported, ${lasted(map.reported_at)} ago.`} />}
      <div className="flex flex-wrap gap-1.5" role="group" aria-label="Projects">
        <FilterChip label="All projects" selected={!picked} onClick={() => setProject(null)} />
        {map.projects.map((p) => <FilterChip key={p.id} label={p.name} selected={picked === p.id} onClick={() => setProject(picked === p.id ? null : p.id)} testid="runtime-project" />)}
      </div>
      {view === "map" ? <MapView cols={cols} selected={host} open={setHost} /> : <TreeView map={map} cols={cols} open={setHost} />}
      <div className="flex flex-wrap items-baseline gap-2.5 rounded-l border border-line bg-surface-1 px-3.5 py-2.5" data-testid="runtime-next">
        <span className="text-xs font-semibold tracking-[0.04em] text-faint uppercase">Up next</span>
        <span className="min-w-0 flex-1 text-s text-fg wrap-anywhere">{upNext(map, picked)}</span>
      </div>
      {map.memory && map.status !== "deleting" && <Memory map={map} memory={map.memory} changed={load} />}
      <p className="m-0 max-w-[760px] text-s text-dim">
        {view === "map" && "Lines join a project's coordinator to its workers; dashed, the worker's host is down or connecting. "}
        {more > 0 && `${more} more workers aren't shown. `}
        {map.reported_at && awake && `Reported ${clock(map.reported_at)}. `}
        Names, states and use only, never transcripts or code.
      </p>
      <HostDrawer map={map} col={cols.find((c) => c.host && c.key === host) ?? null} close={() => setHost(null)} />
    </div>
  );
}

/** What the runtime itself is given: its coordinators, their issues and clones. Worker hosts have their own. */
function Memory({ map, memory, changed }: { map: RuntimeMap; memory: RuntimeMemory; changed: () => Promise<void> }) {
  const toast = useToast();
  const [open, setOpen] = useState(false);
  const [gib, setGib] = useState(memory.gib);
  const awake = map.state === "running";
  const down = map.state === "crashed";
  const size = (g: number) => `${g} GiB${g === memory.default_gib ? " (default)" : ""}`;
  return (
    <div className="flex flex-wrap items-center gap-2.5 rounded-l border border-line bg-surface-1 px-3.5 py-2.5" data-testid="runtime-memory">
      <span className="text-xs font-semibold tracking-[0.04em] text-faint uppercase">Memory</span>
      <span className="min-w-0 flex-1 text-s text-fg">
        {size(memory.gib)}{awake && map.core ? `, ${bytes(map.core.memory_used_bytes)} in use` : ""}. Its worker hosts have their own.
      </span>
      <Button onClick={() => { setGib(memory.gib); setOpen(true); }} data-testid="runtime-memory-change">Change</Button>
      <Dialog open={open} onOpenChange={setOpen} form testid="runtime-memory-dialog" title={`Change the memory of ${runtimeName(map)}'s runtime?`} keep="Cancel"
        action={awake ? "Change and restart" : "Change memory"} running="Changing…" canAct={gib !== memory.gib}
        consequences={[
          awake ? "It is saved and restarts now, which takes a few minutes. Its agents stop, then pick up where they were."
            : down ? "It comes back now from its last snapshot. What came after that is lost."
            : "It has the new memory when it next wakes.",
          "It also moves to the current release, if it isn't on it.",
        ]}
        onAction={async () => {
          await api.setRuntimeMemory(map.id, gib === memory.default_gib ? null : gib);
          await changed(); toast(`Memory set to ${gib} GiB`);
        }}>
        <Field label="Memory">
          <Select value={String(gib)} onValueChange={(v) => setGib(Number(v))} aria-label="Memory" testid="runtime-memory-size">
            {memoryChoices(memory).map((g) => <option key={g} value={String(g)}>{size(g)}</option>)}
          </Select>
        </Field>
      </Dialog>
    </div>
  );
}

function MapView({ cols, selected, open }: { cols: MapColumn[]; selected: string | null; open: (name: string) => void }) {
  const rows = Math.max(...cols.map((c) => c.chips.length));
  return (
    <div className="overflow-x-auto pb-1" data-testid="runtime-map" tabIndex={0} role="region" aria-label="Map of the runtime">
      <div className="relative isolate" style={{ width: mapWidth(cols.length), height: mapHeight(rows) }}>
        {cols.map((c, i) => (
          <HostColumn key={c.key} testid="map-host" index={i} rows={rows} name={c.name} state={<StatePill state={c.state.state} label={c.state.word} />} meta={c.meta}
            cpu={c.cpu} memory={c.memory} heading={c.heading} foot={c.foot} look={c.look} selected={!!c.host && selected === c.key} onOpen={c.host ? () => open(c.key) : undefined}>
            {c.chips.map((w, row) => <WorkerChip key={w.id} row={row} name={w.name} group={w.group} tone={w.tone} detail={w.detail} asks={w.asks} faded={w.faded} />)}
          </HostColumn>
        ))}
        <MapLinks links={links(cols)} columns={cols.length} rows={rows} />
      </div>
    </div>
  );
}

function TreeView({ map, cols, open }: { map: RuntimeMap; cols: MapColumn[]; open: (name: string) => void }) {
  const [shut, setShut] = useState<Set<string>>(new Set());
  const toggle = (k: string) => setShut((s) => { const n = new Set(s); if (n.has(k)) n.delete(k); else n.add(k); return n; });
  const project = (id: string) => map.projects.find((p) => p.id === id)?.name ?? "—";
  return (
    <Table label="Runtime" testid="runtime-tree" head={[{ label: "Name" }, { label: "Kind" }, { label: "State" }, { label: "Project" }, { label: "Memory", className: "text-right" }]}>
      {cols.flatMap((c) => [
        <tr key={c.key} data-testid="tree-host">
          <Td grow><TreeCell depth={0} strong expanded={c.chips.length ? !shut.has(c.key) : undefined} onToggle={() => toggle(c.key)} sub={c.meta || undefined}
            name={c.host ? <button type="button" onClick={() => open(c.key)} className="cursor-pointer border-0 bg-transparent p-0 font-mono text-s text-link hover:underline">{c.name}</button> : c.name} /></Td>
          <Td className="text-s text-dim">{c.host ? "Worker host" : "Runtime"}</Td>
          <Td><StatePill state={c.state.state} label={c.state.word} /></Td>
          <Td className="text-s text-dim">{c.foot}</Td>
          <Td className="w-[140px]"><Meter percent={c.memory} label={`Memory, ${c.name}`} compact /></Td>
        </tr>,
        ...(shut.has(c.key) ? [] : c.chips.map((w) => (
          <tr key={`${c.key}/${w.id}`} data-testid="tree-worker">
            <Td grow><TreeCell depth={1} name={w.name} /></Td>
            <Td className="text-s text-dim">{w.coordinator ? "Coordinator" : "Worker"}</Td>
            <Td className="text-s"><span className="flex items-center gap-1.5"><StatusDot tone={w.tone} />{w.detail}</span></Td>
            <Td className="text-s"><GroupChip group={w.group}>{project(w.project)}</GroupChip></Td>
            <Td right className="text-s tabular-nums text-dim">{bytes(w.faded ? null : w.worker?.memory_bytes)}</Td>
          </tr>))),
      ])}
    </Table>
  );
}

function HostDrawer({ map, col, close }: { map: RuntimeMap; col: MapColumn | null; close: () => void }) {
  const h = col?.host ?? null;
  const up = col?.look === "awake";
  const shares = h && up ? memoryByProject(map, h) : [];
  const level = (p: number | null) => { const l = p == null ? "ok" : meterLevel(p); return l === "ok" ? undefined : l; };
  return (
    <Drawer open={!!h} onOpenChange={(o) => { if (!o) close(); }} kicker="Worker host" title={h?.name ?? ""} testid="runtime-host-drawer" width={440}>
      {h && col && (
        <div className="flex flex-col gap-4">
          <div className="flex flex-col items-start gap-1.5">
            <StatePill state={col.state.state} label={col.state.word} />
            {col.state.note && <span className="text-fg">{col.state.note}</span>}
          </div>
          <HostAlarm id={`worker-host:${map.id}/${h.name}`} />
          {up && h.sample ? (
            <div className="grid grid-cols-2 gap-2">
              <StatTile label="CPU" value={`${Math.round(col.cpu ?? 0)}%`} context="of its cores" level={level(col.cpu)}><Meter percent={col.cpu} label={`CPU, ${h.name}`} compact /></StatTile>
              <StatTile label="Memory" value={`${Math.round(col.memory ?? 0)}%`} context={`${bytes(h.sample.memory_used_bytes)} of ${bytes(h.sample.memory_total_bytes)}`} level={level(col.memory)}><Meter percent={col.memory} label={`Memory, ${h.name}`} compact /></StatTile>
            </div>
          ) : <EmptyState title={col.look === "asleep" ? "Nothing in use" : "No numbers right now"}>{col.look === "asleep" ? "It wakes when a worker is placed on it." : "They come back when it connects."}</EmptyState>}
          {shares.length > 0 && (
            <section className="flex flex-col gap-2">
              <SectionLabel>Memory by project</SectionLabel>
              <StackBar label={`Memory by project on ${h.name}`} segments={shares.map((x) => ({ label: x.name, percent: x.percent, group: x.group, detail: `${x.name}: ${bytes(x.bytes)}` }))} />
              <div className="flex flex-wrap gap-1.5">{shares.map((x) => <GroupChip key={x.project} group={x.group}>{x.name}: {bytes(x.bytes)}</GroupChip>)}</div>
            </section>
          )}
          <Facts rows={[
            ["Node", h.node || "—"],
            ...(up && h.sample ? [["Free disk", bytes(h.sample.disk_free_bytes)] as [string, React.ReactNode]] : []),
            ...(h.since && map.state === "running" ? [[`In this state`, `for ${lasted(h.since)}`] as [string, React.ReactNode]] : []),
            ...(h.sample ? [["Last measured", clock(h.sample.at)] as [string, React.ReactNode]] : []),
          ]} />
          <section className="flex flex-col gap-2">
            <SectionLabel>{up ? "Workers here" : "Workers that last ran here"}</SectionLabel>
            {col.chips.length === 0 ? <span className="text-s text-dim">None.</span> : (
              <div className="flex flex-col rounded-l border border-line">
                {col.chips.map((w) => (
                  <div key={w.id} className="flex items-center gap-2.5 border-t border-line px-3 py-2 first:border-t-0">
                    <span className="flex min-w-0 flex-1 flex-col"><span className="wrap-anywhere">{w.name}</span>
                      <span className="flex items-center gap-1.5 text-s text-dim"><StatusDot tone={w.tone} />{w.detail}{w.worker?.since ? ` · ${lasted(w.worker.since)}` : ""}</span></span>
                    <span className="text-s text-dim tabular-nums">{up ? bytes(w.worker?.memory_bytes) : ""}</span>
                  </div>
                ))}
              </div>
            )}
          </section>
        </div>
      )}
    </Drawer>
  );
}

/** The host's open alarm, with a snooze. Nothing when it has none. */
function HostAlarm({ id }: { id: string }) {
  const toast = useToast();
  const [alarm, setAlarm] = useState<InstanceAlarm | null>(null);
  const load = useCallback(async () => {
    try { setAlarm((await api.instanceAlarms()).alarms.find((a) => a.id === id) ?? null); } catch { setAlarm(null); }
  }, [id]);
  useEffect(() => { setAlarm(null); void load(); }, [load]);
  if (!alarm) return null;
  const snooze = async (hours: number | null) => {
    try { await api.snoozeAlarm(id, hours); await load(); } catch (e) { toast(e instanceof Error ? e.message : String(e)); }
  };
  return (
    <div className="flex flex-col items-start gap-2">
      <div className="w-full rounded-l border border-line"><AlarmRow state={alarm.state} title={alarm.title} note={alarmNote(alarm)} since={alarmWhen(alarm)} /></div>
      <Button onClick={() => void snooze(alarm.snoozed_until ? null : 1)} data-testid="host-snooze">{alarm.snoozed_until ? "Stop snoozing" : "Snooze alarm 1 hour"}</Button>
    </div>
  );
}
