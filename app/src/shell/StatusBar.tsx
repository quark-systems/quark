// The status bar along the bottom of the window: whether it is connected, then what runs and what limits it.
// Which connection it shows, and changing it, is at the top of the left list.
// Every item is short and fixed; a name in it (a data plane, an account) truncates with Fit.
import React, { useEffect, useMemo, useState } from "react";
import { Account, daemonUrl, isHostedPage } from "../api";
import { loadAccounts, useStore } from "../store";
import { href } from "../nav";
import { Fit, Icon } from "../ui";
import { HarnessLogo } from "../components/WorkerCard/HarnessLogo";
import { harnessMark } from "../components/WorkerCard/harnessMarks";
import { unlistedIds } from "./groups";
import { useShowHidden } from "./reveal";
import { HealthItem } from "./SystemHealth";

/** Remaining quota at or under which the account turns yellow, and red. */
export const QUOTA_LOW = 20;
export const QUOTA_OUT = 5;

/** The enabled account with the least quota left, among those with a reading. */
export function tightestAccount(accounts: Account[]): { account: Account; percent: number } | null {
  let best: { account: Account; percent: number } | null = null;
  for (const a of accounts) {
    if (a.enabled === false || a.removing || a.quota.state !== "known" || a.quota.remaining_percent == null) continue;
    const percent = Math.round(a.quota.remaining_percent);
    if (!best || percent < best.percent) best = { account: a, percent };
  }
  return best;
}

/** Workers running and waiting to start, in the projects the left list shows. */
export function workerCounts(tasks: { project_id: string; state: string; cleared_at?: string | null }[], unlisted: Set<string>) {
  let running = 0, queued = 0;
  for (const t of tasks) {
    if (t.cleared_at || unlisted.has(t.project_id)) continue;
    if (t.state === "running") running++;
    else if (t.state === "queued") queued++;
  }
  return { running, queued };
}

export function StatusBar() {
  const connected = useStore((s) => s.connected);
  const error = useStore((s) => s.error);
  const health = useStore((s) => s.health);
  // Served by a hosted quarkd, the page belongs to that daemon: its address is shown.
  const hosted = isHostedPage() || !!health?.hosted;

  return (
    <footer className="statusbar" data-testid="statusbar">
      <span className={"sb-item " + (connected ? "ok" : "bad")} data-testid="connection"
        title={health ? `quarkd ${health.build ?? health.version}` : undefined}>
        <span className={"ui-dot " + (connected ? "ready" : "failed")} aria-hidden="true" />{connected ? "connected" : "disconnected"}
      </span>
      {hosted && <span className="mono sb-item sb-name" data-testid="daemon-url"><Fit>{daemonUrl()}</Fit></span>}
      {connected && <HealthItem />}
      {connected && <Workers />}
      {connected && <Quota />}
      {error && <Fit className="bad">{error}</Fit>}
      <span className="spacer" />
      {health && <a className="sb-item" href={href({ name: "about" })} data-testid="statusbar-version"
        title="About Quark: versions and what changed">quarkd <Fit>{health.build ?? health.version}</Fit></a>}
    </footer>
  );
}

function Workers() {
  const tasks = useStore((s) => s.tasks);
  const projects = useStore((s) => s.projects);
  const showHidden = useShowHidden();
  const { running, queued } = useMemo(() => workerCounts(Object.values(tasks), unlistedIds(projects, showHidden)), [tasks, projects, showHidden]);
  if (!running && !queued) return <span className="sb-item" data-testid="statusbar-workers">no workers running</span>;
  return (
    <span className="sb-item" data-testid="statusbar-workers" title="Workers running and queued, in every project">
      {running > 0 && <><span className="ui-dot busy" aria-hidden="true" />{running} running</>}
      {running > 0 && queued > 0 && " · "}
      {queued > 0 && `${queued} queued`}
    </span>
  );
}

function Quota() {
  const accounts = useStore((s) => s.accounts);
  const available = useStore((s) => s.accountsAvailable);
  const [tried, setTried] = useState(false);
  useEffect(() => {
    // Quota readings arrive as events once the accounts are loaded; load them once if no screen has.
    if (available === null && !tried) { setTried(true); loadAccounts().catch(() => undefined); }
  }, [available, tried]);
  const tight = useMemo(() => tightestAccount(Object.values(accounts)), [accounts]);
  if (!tight) return null;
  const { account: a, percent } = tight;
  // A harness's default login is named for the harness ("Kiro CLI"), not "Default".
  const name = a.default ? [harnessMark(a.harness).name, a.identity].filter(Boolean).join(" · ") : a.label;
  const tone = percent <= QUOTA_OUT ? "bad" : percent <= QUOTA_LOW ? "warn" : "";
  return (
    <a className={"link sb-item sb-name " + tone} href={href({ name: "accounts" })} data-testid="statusbar-quota" data-person-text="1"
      title={`${name}: ${percent}% of its quota left, the least of any account. Open Accounts.`}>
      <HarnessLogo harness={a.harness} size={12} />
      <Fit>{name}</Fit><span className="shrink-0">{percent}% left</span>
    </a>
  );
}
