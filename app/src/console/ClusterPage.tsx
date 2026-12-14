// Console: one runtime. What Quark Cloud and the Quark Cluster can say about its runtime now: its
// coordinator and worker hosts, its health checks, and its settings, with Put to sleep, Upgrade and
// Delete for its owner and admins.
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { api, type CloudCluster, type CloudOrg, type LiveCluster, type OrgMember, type Usage, type WorkerHost } from "./api";
import { clusterRow, hours, when } from "./model";
import { Button, Dot, StatePill, type DotStatus } from "./parts";

type Tab = "fleet" | "health" | "usage" | "settings";

/** This month's awake hours by day, as bars: one per day from the 1st to today. */
function UsageTab({ usage, id }: { usage: Usage | null | undefined; id: string }) {
  if (usage === undefined) return <p className="ink-3">Loading…</p>;
  if (usage === null) return <p className="ink-3">Quark Cloud couldn't say how long this runtime was awake.</p>;
  const mine = usage.clusters[id];
  const by = new Map((mine?.days ?? []).map((d) => [d.day, d.hours]));
  const days: { day: string; hours: number }[] = [];
  for (let d = new Date(`${usage.from}T00:00:00Z`); d.toISOString().slice(0, 10) <= usage.to; d.setUTCDate(d.getUTCDate() + 1)) {
    const k = d.toISOString().slice(0, 10);
    days.push({ day: k, hours: by.get(k) ?? 0 });
  }
  const top = Math.max(1, ...days.map((d) => d.hours));
  const month = new Date(`${usage.from}T00:00:00Z`).toLocaleString(undefined, { month: "long", timeZone: "UTC" });
  return (
    <section aria-label="Usage" className="c-card" style={{ maxWidth: 880 }}>
      <div className="c-row" style={{ alignItems: "baseline" }}>
        <span className="title" data-testid="awake-total">{hours(mine?.awake_hours)}</span>
        <span className="ink-3">awake in {month}, over {days.filter((d) => d.hours > 0).length} day{days.filter((d) => d.hours > 0).length === 1 ? "" : "s"}</span>
      </div>
      <div className="c-usage" role="img" aria-label={`Awake hours each day of ${month}`}>
        {days.map((d) => (
          <div key={d.day} className="c-usage-day" title={`${d.day}: ${hours(d.hours)}`}>
            <i style={{ height: `${Math.round((d.hours / top) * 100)}%` }} />
            <span className="small ink-4">{Number(d.day.slice(8))}</span>
          </div>
        ))}
      </div>
      <span className="small ink-3">
        Awake time is what a runtime costs; asleep is storage only. Measured from its runtime's heartbeat, sent each minute it's awake.
        Worker hosts aren't counted yet.
      </span>
    </section>
  );
}

function hostState(state: string | null | undefined): { label: string; dot: DotStatus } {
  if (state === "running") return { label: "Awake", dot: "ok" };
  if (state === "suspended" || state === "suspending") return { label: "Asleep", dot: "idle" };
  if (state === "resuming" || state === "creating") return { label: "Waking", dot: "warn" };
  if (state === "crashed") return { label: "Crashed", dot: "danger" };
  return { label: state ? state[0].toUpperCase() + state.slice(1) : "Not reported", dot: "idle" };
}

function HostCard({ title, sub, state, children }: { title: string; sub: string; state: string | null | undefined; children?: React.ReactNode }) {
  const s = hostState(state);
  return (
    <div className={"c-host" + (s.label === "Asleep" ? " asleep" : "")} data-testid="host">
      <div className="c-row" style={{ flexWrap: "nowrap" }}>
        <Dot status={s.dot} /><span className="name">{title}</span>
        <span className={"c-tag" + (s.label === "Awake" ? " ok" : "")} style={{ marginLeft: "auto" }}>{s.label}</span>
      </div>
      <span className="small ink-3">{sub}</span>
      {children}
    </div>
  );
}

interface Check { name: string; detail: string; when: string; dot: DotStatus }

export function ClusterPage({ org, id, me, back }: { org: CloudOrg; id: string; me: string; back: { href: string; onClick: (e: React.MouseEvent) => void } }) {
  const [cluster, setCluster] = useState<CloudCluster | null | undefined>(undefined);
  const [live, setLive] = useState<LiveCluster | undefined>(undefined);
  const [reachable, setReachable] = useState<boolean | null>(null);
  const [members, setMembers] = useState<OrgMember[]>([]);
  const [tab, setTab] = useState<Tab>("fleet");
  const [busy, setBusy] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [now, setNow] = useState(Date.now());
  const [usage, setUsage] = useState<Usage | null | undefined>(undefined);

  const load = useCallback(() => {
    api.clusters(org.id).then((all) => { setCluster(all.find((c) => c.id === id) ?? null); setNow(Date.now()); })
      .catch((e) => setErr(e instanceof Error ? e.message : String(e)));
    api.fleet(org.id).then((f) => { setLive(f.clusters[id]); setReachable(f.reachable); }).catch(() => setReachable(false));
    api.members(org.id).then(setMembers).catch(() => {});
    api.usage(org.id).then(setUsage).catch(() => setUsage(null));
  }, [org.id, id]);
  useEffect(() => {
    load();
    const t = setInterval(load, 15_000);
    return () => clearInterval(t);
  }, [load]);

  const row = useMemo(() => cluster ? clusterRow(cluster, live, members, now) : null, [cluster, live, members, now]);
  useEffect(() => { if (cluster) document.title = `${cluster.name} · Quark Cloud`; }, [cluster]);
  if (cluster === undefined) return <p className="ink-3">Loading…</p>;
  if (cluster === null || !row) return <p className="ink-3">No such runtime in {org.name}. <a {...back}>Settings</a></p>;

  const mine = cluster.created_by === me;
  const can = org.role === "admin" || mine;
  // A project's runtime is its owner's alone; one from before projects had owners is its admins'.
  const enter = mine || (!cluster.created_by && org.role === "admin");
  const asleep = live?.state === "suspended";
  const hosts: WorkerHost[] = live?.worker_hosts ?? [];
  const act = async (what: string, f: () => Promise<unknown>, done: string) => {
    setBusy(what);
    setErr(null);
    setNote(null);
    try { await f(); setNote(done); load(); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); } finally { setBusy(null); }
  };
  const remove = () => {
    if (!window.confirm(`Delete ${cluster.name}? Its files, tasks and history are deleted with it. This can't be undone.`)) return;
    void act("delete", () => api.deleteCluster(org.id, id), "Deleted.").then(() => back.onClick({ preventDefault() {}, button: 0 } as React.MouseEvent));
  };

  const seen = when(cluster.last_seen, now);
  const checks: Check[] = [
    { name: "Core", detail: cluster.status === "active" ? (row.state === "busy" ? "Running, registered with Quark Cloud · heartbeat every 30 s" : asleep ? "Asleep: it wakes when someone opens it or a task needs it" : "Registered with Quark Cloud, not reporting now") : row.stateLabel,
      when: seen, dot: row.state === "busy" || asleep ? "ok" : row.state === "failed" ? "danger" : "warn" },
    { name: "Sign-in", detail: cluster.status === "active" ? "Accepts Quark Cloud tokens · signing keys fetched at registration" : "Not registered yet", when: seen, dot: cluster.status === "active" ? "ok" : "idle" },
    { name: "Version", detail: `${cluster.version ?? "Not reported"}${live?.current === true ? ", the newest" : live?.current === false ? ": a newer image is ready" : ""}`,
      when: seen, dot: live?.current === false ? "warn" : live?.current === true ? "ok" : "idle" },
    { name: "Worker hosts", detail: hosts.length ? `${hosts.filter((h) => h.state === "running").length} of ${hosts.length} awake · each sleeps when it has no work` : "None yet: the core makes them when work needs more room", when: "Now", dot: hosts.length ? "ok" : "idle" },
    { name: "Quark Cluster", detail: reachable === null ? "Checking…" : reachable ? "Answering for this runtime" : "Quark Cloud couldn't ask the Quark Cluster", when: "Now", dot: reachable === null ? "idle" : reachable ? "ok" : "danger" },
  ];
  const problems = checks.filter((c) => c.dot === "warn" || c.dot === "danger");

  return (
    <>
      <header className="c-head">
        <a className="ink-3" {...back}>Runtimes</a><span className="ink-4">›</span>
        <h1 className="title">{cluster.name}</h1>
        <StatePill state={row.state} label={row.stateLabel} />
        <span className="ink-3">{cluster.version ?? "version not reported"} · Owner {row.owner}</span>
        <div className="actions">
          {cluster.status === "active" && enter && <a className="qs-btn qs-btn-secondary" href={`/dp/${encodeURIComponent(id)}/`}>Open</a>}
          {can && cluster.region === "cluster" && cluster.status === "active" && !asleep && (
            <Button disabled={!!busy} onClick={() => void act("sleep", () => api.suspendCluster(org.id, id), "Asleep. It wakes when someone opens it or a task needs it.")}>
              {busy === "sleep" ? "Putting to sleep…" : "Put to sleep"}
            </Button>
          )}
          {can && row.outdated && (
            <Button variant="primary" disabled={!!busy} onClick={() => {
              if (window.confirm(`Upgrade ${cluster.name}? It goes to sleep (anything running stops), switches to the newest image, and wakes on its next use with its files and projects.`))
                void act("upgrade", () => api.upgradeCluster(org.id, id), "Upgraded. It runs the newest image from its next wake.");
            }}>{busy === "upgrade" ? "Upgrading…" : "Upgrade"}</Button>
          )}
        </div>
      </header>
      <nav className="c-tabs" aria-label="Runtime">
        {(["fleet", "health", "usage", "settings"] as Tab[]).map((t) => (
          <button key={t} type="button" aria-current={tab === t ? "page" : undefined} onClick={() => setTab(t)}>{t[0].toUpperCase() + t.slice(1)}</button>
        ))}
      </nav>
      {err && <div className="c-error" role="alert">{err}</div>}
      {note && <div className="c-banner calm" role="status"><span className="ink-2">{note}</span></div>}

      {tab === "fleet" && (
        <section aria-label="Fleet">
          <p className="ink-3">{1 + hosts.length} host{hosts.length ? "s" : ""} · {(asleep ? 0 : 1) + hosts.filter((h) => h.state === "running").length} awake</p>
          <div className="c-hosts">
            <HostCard title="Coordinator host" sub="Runs the coordinators of the projects in it, and their workers when there is room" state={live?.state ?? (row.state === "busy" ? "running" : null)} />
            {hosts.map((h) => <HostCard key={h.name} title={`Worker host ${h.name}`} sub={h.state === "suspended" ? "Scaled to zero · wakes in seconds when work arrives" : "Runs workers for the core"} state={h.state} />)}
          </div>
          {hosts.length === 0 && <p className="small ink-3">No worker hosts yet. They're added, up to the runtime's limit, when workers need more room.</p>}
        </section>
      )}

      {tab === "health" && (
        <section aria-label="Health">
          <div className={"c-banner" + (problems.length ? "" : " calm")} role="status">
            <StatePill state={problems.length ? "needs" : "done"} label={problems.length ? `${problems.length} to look at` : "All good"} />
            <span className="ink-2">{checks.length - problems.length} of {checks.length} checks pass{problems.length ? `: ${problems.map((p) => p.name).join(", ")}` : ""}.</span>
          </div>
          <div className="c-table-box">
            <table className="c-table" data-testid="checks">
              <tbody>
                {checks.map((c) => (
                  <tr key={c.name}><td style={{ width: 40 }}><Dot status={c.dot} /></td><td style={{ width: 180 }}><span className="name">{c.name}</span></td><td className="ink-2">{c.detail}</td><td className="ink-3" style={{ width: 110, textAlign: "right" }}>{c.when}</td></tr>
                ))}
              </tbody>
            </table>
          </div>
        </section>
      )}

      {tab === "usage" && <UsageTab usage={usage} id={id} />}

      {tab === "settings" && (
        <section aria-label="Settings" className="c-card" style={{ maxWidth: 720 }}>
          {[["Name", cluster.name], ["Owner", row.owner], ["Made", new Date(cluster.created_at).toLocaleString()], ["Where", cluster.region === "cluster" ? "On the Quark Cluster" : cluster.region], ["ID", cluster.id]].map(([k, v]) => (
            <div className="c-row" key={k}><span className="ink-3" style={{ width: 120 }}>{k}</span><span className={k === "ID" ? "mono-id ink-2" : "ink-2"}>{v}</span></div>
          ))}
          {can && (
            <div className="c-row" style={{ marginTop: 8 }}>
              <Button variant="danger" disabled={!!busy} onClick={remove}>Delete {cluster.name}</Button>
              <span className="small ink-3">Its files, tasks and history go with it.</span>
            </div>
          )}
        </section>
      )}
    </>
  );
}
