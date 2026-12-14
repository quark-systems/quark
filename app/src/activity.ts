// Tells a Quark Cluster someone is using its app, so it doesn't go to sleep under them
// (workspace-gateway clusters.go activePath; the idle controller counts it as activity).
// Open tabs' own traffic (polls, reconnects) is deliberately not activity, so a forgotten
// tab doesn't keep a Cluster awake: this pings only while the tab is visible and had input
// (a key, click, scroll or touch) in the last few minutes. It never wakes an asleep Cluster.
import { daemonFetch, daemonUrl } from "./api/client";
import { onCluster } from "./cloud";

/** How often a tab in use says so. The gateway records at most one a Cluster each 30 s. */
export const PING_EVERY = 60_000;
/** How long after the last input a visible tab still counts as in use: reading counts too. */
export const IN_USE_FOR = 10 * 60_000;

/** Whether a tab is in use now: visible, with input in the last IN_USE_FOR. */
export function inUse(now: number, lastInput: number, visible: boolean): boolean {
  return visible && now - lastInput < IN_USE_FOR;
}

/** Starts the pings; returns the stop. They go out only while this window shows a Cluster (it can switch). */
export function startActivityPings(): () => void {
  if (typeof window === "undefined") return () => {};
  let lastInput = Date.now(); // opening the app is using it
  const input = () => { lastInput = Date.now(); };
  const events = ["pointerdown", "keydown", "wheel", "touchstart"] as const;
  for (const e of events) window.addEventListener(e, input, { passive: true, capture: true });
  const ping = () => {
    if (!onCluster() || !inUse(Date.now(), lastInput, document.visibilityState === "visible")) return;
    void daemonFetch(`${daemonUrl()}/_gateway/active`, { method: "POST" }).catch(() => {});
  };
  // Coming back to the tab counts, and says so at once.
  const shown = () => { if (document.visibilityState === "visible") { input(); ping(); } };
  document.addEventListener("visibilitychange", shown);
  ping();
  const t = window.setInterval(ping, PING_EVERY);
  return () => {
    window.clearInterval(t);
    document.removeEventListener("visibilitychange", shown);
    for (const e of events) window.removeEventListener(e, input, { capture: true });
  };
}
