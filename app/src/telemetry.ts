// The telemetry setting as the app shows it: one copy of GET /v1/telemetry shared by the
// Privacy screen and the first-run ask, kept in step with analytics.ts. quarkd owns the choice.
import { useSyncExternalStore } from "react";
import { api, NotAvailable, type TelemetryLevel, type TelemetryStatus } from "./api";
import { applyTelemetry, canSend } from "./analytics";
import { onNewSignin, signinEpochNow } from "./store";

const ASKED = "quark.telemetry.asked";

let status: TelemetryStatus | null = null;
const ls = new Set<() => void>();

onNewSignin(() => { status = null; ls.forEach((l) => l()); });

function set(s: TelemetryStatus | null) {
  status = s;
  applyTelemetry(s);
  ls.forEach((l) => l());
}

export function useTelemetry(): TelemetryStatus | null {
  return useSyncExternalStore((l) => { ls.add(l); return () => ls.delete(l); }, () => status);
}

/** Whether Privacy is offered at all: only where telemetry can be sent. */
export function useTelemetryShown(): boolean {
  return canSend(useTelemetry());
}

/** Reads the setting from quarkd. A quarkd without telemetry leaves it unknown. */
export async function loadTelemetry() {
  const epoch = signinEpochNow();
  try { const s = await api.telemetry(); if (signinEpochNow() === epoch) set(s); }
  catch (e) { if (signinEpochNow() === epoch && !(e instanceof NotAvailable)) console.warn("telemetry", e); }
}

/** Chooses a level, and remembers the person answered the first-run ask. */
export async function chooseTelemetry(level: TelemetryLevel) {
  markAsked();
  const epoch = signinEpochNow();
  const s = await api.setTelemetry(level);
  if (signinEpochNow() === epoch) set(s);
}

export function markAsked() {
  try { localStorage.setItem(ASKED, "1"); } catch { /* storage unavailable */ }
  ls.forEach((l) => l());
}

function asked(): boolean {
  try { return localStorage.getItem(ASKED) === "1"; } catch { return true; }
}

/** Whether to ask once: this build can send, telemetry is off by the person's own default,
 * nothing in quarkd's environment decides it, and they haven't answered. On a Quark Cluster
 * the org's policy decides, so there is no ask. */
export function shouldAsk(s: TelemetryStatus | null, answered = asked(), cluster = false, sends = canSend(s)): boolean {
  if (!s || answered || cluster || !sends) return false;
  return s.level === "off" && (s.limit === null || s.limit === "no_key");
}

export { LEVELS } from "./telemetryLevels";

/** Why the level in effect differs from the chosen one, in a sentence. */
export function limitText(s: TelemetryStatus): string | null {
  switch (s.limit) {
    case "do_not_track": return "DO_NOT_TRACK is set where quarkd runs, so nothing is shared.";
    case "environment": return `QUARK_TELEMETRY is set where quarkd runs, so the level is ${s.effective}.`;
    case "org": return `Your organization's telemetry policy sets this project's level to ${s.effective}. Change your own level in the console, within what the org allows.`;
    case "no_key": return "This build of Quark has no telemetry key, so nothing is sent. Events are still listed below.";
    default: return null;
  }
}
