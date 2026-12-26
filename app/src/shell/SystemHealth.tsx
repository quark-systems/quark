// System health in the shell: a light in the status bar that opens the list of problems, and a
// banner over the screen while something stops or slows work. Both read the same reading
// (systemHealth.ts); hosts are plumbing, so the words say what it means for your workers.
import React, { useEffect, useState } from "react";
import { api, type HealthCheck } from "../api";
import { AlarmRow, Banner, Button, ButtonLink, Popover, type AlarmState } from "../ui";
import { actionHref, bannerChecks, bannerTone, refreshSystemHealth, sinceLabel, useSystemHealth } from "../systemHealth";

const OPEN = "quark:open-health";
/** Opens the status bar's health list from anywhere in the window. */
export function openHealthPanel() { window.dispatchEvent(new Event(OPEN)); }

const ALARM: Record<HealthCheck["state"], AlarmState> = { ok: "done", watching: "warn", repairing: "busy", needs_you: "needs" };

function CheckRow({ c, onGo }: { c: HealthCheck; onGo: () => void }) {
  const to = c.action && c.action.target !== "dismiss-kill" ? actionHref(c.action.target) : null;
  const dismiss = async () => {
    await api.dismissKill();
    await refreshSystemHealth(true);
    onGo();
  };
  return (
    <div className="flex flex-col" data-testid="health-check" data-id={c.id}>
      <AlarmRow state={ALARM[c.state]} title={c.title} since={sinceLabel(c.since)}
        note={<>{c.summary}{c.detail && <span className="mt-1 block text-faint">{c.detail}</span>}</>} />
      {c.action?.target === "dismiss-kill" && (
        <div className="flex justify-end px-4 pb-2">
          <Button kind="quiet" onClick={() => void dismiss()} data-testid="health-dismiss">Dismiss</Button>
        </div>
      )}
      {c.action && to && (
        <div className="flex justify-end px-4 pb-2">
          <ButtonLink kind="quiet" href={to} onClick={onGo} data-testid="health-action">{c.action.label}</ButtonLink>
        </div>
      )}
    </div>
  );
}

/** The status bar's light: what the system says in a word or two, opening every problem. */
export function HealthItem() {
  const { health } = useSystemHealth();
  const [open, setOpen] = useState(false);
  const [checking, setChecking] = useState(false);
  useEffect(() => {
    const o = () => setOpen(true);
    window.addEventListener(OPEN, o);
    return () => window.removeEventListener(OPEN, o);
  }, []);
  if (!health) return null;
  const n = health.checks.length;
  const [dot, word] = health.level === "down" ? ["failed", "Workers can't start"]
    : n ? [health.checks.some((c) => c.state === "needs_you") ? "needs-you" : "busy", n === 1 ? "1 problem" : `${n} problems`]
    : ["ready", "Healthy"];
  const tone = health.level === "down" ? "bad" : n ? "warn" : "";
  const again = async () => { setChecking(true); try { await refreshSystemHealth(true); } finally { setChecking(false); } };
  return (
    <Popover open={open} onOpenChange={setOpen} label="System health" width={440} align="start" testid="health-panel"
      trigger={
        <button type="button" className={"link sb-item " + tone} data-testid="statusbar-health" data-level={health.level}
          title={`System health: ${health.headline}`}>
          <span className={"ui-dot " + dot} aria-hidden="true" />{word}
        </button>
      }>
      <div className="flex items-center gap-2">
        <b className="min-w-0 flex-1 font-semibold wrap-anywhere">{health.headline}</b>
        <Button kind="quiet" onClick={again} disabled={checking} data-testid="health-check-again">
          {checking ? "Checking…" : "Check again"}
        </Button>
      </div>
      {n === 0
        ? <p className="m-0 text-dim">Workers can start, hosts are up, and your accounts are signed in.</p>
        : <div className="-mx-3.5 flex flex-col divide-y divide-line">{health.checks.map((c) => <CheckRow key={c.id} c={c} onGo={() => setOpen(false)} />)}</div>}
    </Popover>
  );
}

/** Over the screen while something stops new workers, waits on someone, or is being repaired. */
export function HealthBanner() {
  const { health } = useSystemHealth();
  const checks = bannerChecks(health);
  if (!health || !checks.length) return null;
  const first = checks[0];
  const more = checks.length - 1;
  const to = first.action ? actionHref(first.action.target) : null;
  return (
    <div className="px-3 pt-2" data-testid="health-banner-wrap">
      <Banner tone={bannerTone(checks)} testid="health-banner" title={first.title}
        action={<>
          {first.action && to && <ButtonLink kind="secondary" href={to}>{first.action.label}</ButtonLink>}
          <Button kind="quiet" onClick={openHealthPanel} data-testid="health-banner-details">
            {more ? `${more} more` : "Details"}
          </Button>
        </>}>
        {first.summary}
      </Banner>
    </div>
  );
}
