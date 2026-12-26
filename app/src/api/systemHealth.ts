// Whether Quark can do work right now, in plain words (crate::system_health).

import { enc, req } from "./client";

/** ok; degraded: some work is slow or waits; down: new workers can't start. */
export type HealthLevel = "ok" | "degraded" | "down";
/** watching: worth a look; repairing: Quark is on it; needs_you: stays broken until someone acts. */
export type HealthState = "ok" | "watching" | "repairing" | "needs_you";
/** `target`: `accounts`, `hosts`, `setup` or `project:<id>`. */
export interface HealthAction { label: string; target: string }
export interface HealthCheck {
  /** Stable while the trouble is the same. */
  id: string;
  area: "workers" | "worker_hosts" | "accounts" | "machine" | string;
  state: HealthState;
  /** New workers can't start while this lasts. */
  blocks_work: boolean;
  title: string; summary: string;
  detail?: string | null; since?: string | null;
  /** Empty: every project. */
  projects?: string[];
  action?: HealthAction | null;
}
export interface SystemHealth { level: HealthLevel; headline: string; checks: HealthCheck[]; checked_at: string }

export const systemHealthApi = {
  dismissKill: () => req<SystemHealth>("POST", "/v1/system-health:dismiss"),
  systemHealth: (opts: { project?: string; fresh?: boolean } = {}) => {
    const q = [opts.project ? `project=${enc(opts.project)}` : "", opts.fresh ? "fresh=true" : ""].filter(Boolean).join("&");
    return req<SystemHealth>("GET", `/v1/system-health${q ? `?${q}` : ""}`);
  },
};
