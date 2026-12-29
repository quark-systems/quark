// System health in the app: read GET /v1/system-health about every 30 seconds while connected (and
// when the window comes back to the front), and say what is new. The status bar shows its light,
// a banner shows what stops or slows work, and both open the list of problems.
import { useEffect, useSyncExternalStore } from "react";
import { api, type HealthCheck, type SystemHealth } from "./api";
import { href, type Route } from "./nav";
import { onNewSignin, signinEpochNow, useStore } from "./store";

export const POLL_MS = 30_000;

/** What a banner is shown for: anything that stops new workers, waits on a person, or is being repaired. */
export function bannerChecks(h: SystemHealth | null): HealthCheck[] {
  if (!h) return [];
  return h.checks.filter((c) => c.blocks_work || c.state === "needs_you" || c.state === "repairing");
}

/** Checks in `next` that were not in `prev`: trouble that just started. */
export function newTrouble(prev: SystemHealth | null, next: SystemHealth): HealthCheck[] {
  const seen = new Set((prev?.checks ?? []).map((c) => c.id));
  return next.checks.filter((c) => !seen.has(c.id));
}

/** Where a check's action goes in the app. */
export function actionRoute(target: string): Route | null {
  if (target === "accounts" || target === "hosts" || target === "setup") return { name: target };
  if (target.startsWith("project:")) return { name: "project", id: target.slice("project:".length) };
  return null;
}

export function actionHref(target: string): string | null {
  const r = actionRoute(target);
  return r ? href(r) : null;
}

/** The banner's tone: danger when work stops or waits on someone, info while Quark repairs it. */
export function bannerTone(checks: HealthCheck[]): "danger" | "info" {
  return checks.some((c) => c.blocks_work || c.state === "needs_you") ? "danger" : "info";
}

/** "for 12m", "for 3h", from an RFC 3339 time. */
export function sinceLabel(since: string | null | undefined, now = Date.now()): string | undefined {
  if (!since) return undefined;
  const t = Date.parse(since);
  if (Number.isNaN(t)) return undefined;
  const m = Math.max(0, Math.round((now - t) / 60_000));
  if (m < 1) return "just now";
  if (m < 60) return `for ${m}m`;
  const h = Math.round(m / 60);
  return h < 48 ? `for ${h}h` : `for ${Math.round(h / 24)}d`;
}

interface Snapshot { health: SystemHealth | null; fresh: HealthCheck[]; error: string | null }
let snap: Snapshot = { health: null, fresh: [], error: null };
const listeners = new Set<() => void>();
let timer: ReturnType<typeof setInterval> | null = null;
let inflight = false;

onNewSignin(() => { snap = { health: null, fresh: [], error: null }; inflight = false; listeners.forEach((l) => l()); });

function emit(next: Snapshot) { snap = next; listeners.forEach((l) => l()); }

/** Read it now; `fresh` runs this machine's setup checks again too. */
export async function refreshSystemHealth(fresh = false): Promise<void> {
  if (inflight && !fresh) return;
  inflight = true;
  const epoch = signinEpochNow();
  const current = () => signinEpochNow() === epoch;
  try {
    const h = await api.systemHealth({ fresh });
    if (current()) emit({ health: h, fresh: newTrouble(snap.health, h), error: null });
  } catch (e) {
    // An older quarkd has no such route, or the connection dropped: the status bar says so already.
    if (current()) emit({ ...snap, error: String((e as Error)?.message ?? e) });
  } finally {
    if (current()) inflight = false;
  }
}

function onFocus() { if (document.visibilityState !== "hidden") void refreshSystemHealth(); }

function subscribe(l: () => void) {
  listeners.add(l);
  if (!timer) {
    timer = setInterval(() => { if (document.visibilityState !== "hidden") void refreshSystemHealth(); }, POLL_MS);
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onFocus);
  }
  return () => {
    listeners.delete(l);
    if (!listeners.size && timer) {
      clearInterval(timer); timer = null;
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onFocus);
    }
  };
}

/** The latest reading, kept fresh while anything shows it; null until the first read or while disconnected. */
export function useSystemHealth(): Snapshot {
  const connected = useStore((s) => s.connected);
  const s = useSyncExternalStore(subscribe, () => snap);
  useEffect(() => { if (connected) void refreshSystemHealth(); }, [connected]);
  return connected ? s : { health: null, fresh: [], error: null };
}
