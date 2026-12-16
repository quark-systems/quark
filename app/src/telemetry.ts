// The telemetry setting as the app shows it: one copy of GET /v1/telemetry shared by the
// Privacy screen and the first-run ask, kept in step with analytics.ts. quarkd owns the choice.
import { useSyncExternalStore } from "react";
import { api, NotAvailable, type TelemetryLevel, type TelemetryStatus } from "./api";
import { applyTelemetry, HAS_KEY } from "./analytics";

const ASKED = "quark.telemetry.asked";

let status: TelemetryStatus | null = null;
const ls = new Set<() => void>();

function set(s: TelemetryStatus | null) {
  status = s;
  applyTelemetry(s);
  ls.forEach((l) => l());
}

export function useTelemetry(): TelemetryStatus | null {
  return useSyncExternalStore((l) => { ls.add(l); return () => ls.delete(l); }, () => status);
}

/** Reads the setting from quarkd. A quarkd without telemetry leaves it unknown. */
export async function loadTelemetry() {
  try { set(await api.telemetry()); }
  catch (e) { if (!(e instanceof NotAvailable)) console.warn("telemetry", e); }
}

/** Chooses a level, and remembers the person answered the first-run ask. */
export async function chooseTelemetry(level: TelemetryLevel) {
  markAsked();
  set(await api.setTelemetry(level));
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
export function shouldAsk(s: TelemetryStatus | null, answered = asked(), cluster = false, canSend = HAS_KEY): boolean {
  if (!s || answered || cluster || !canSend) return false;
  return s.level === "off" && (s.limit === null || s.limit === "no_key");
}

export const LEVELS: { value: TelemetryLevel; label: string; description: string }[] = [
  { value: "off", label: "Off", description: "Nothing is shared." },
  { value: "usage", label: "Usage", description: "Which features you use, how screens are used with all text hidden, and AI usage: models, tokens, cost and timings. Never prompts, code, file paths or names." },
  { value: "content", label: "Usage and content", description: "Usage, plus prompts, agent replies and tool output, and screens with their text shown. Keys and passwords are always hidden." },
];

/** Why the level in effect differs from the chosen one, in a sentence. */
export function limitText(s: TelemetryStatus): string | null {
  switch (s.limit) {
    case "do_not_track": return "DO_NOT_TRACK is set where quarkd runs, so nothing is shared.";
    case "environment": return `QUARK_TELEMETRY is set where quarkd runs, so the level is ${s.effective}.`;
    case "no_key": return "This build of Quark has no telemetry key, so nothing is sent. Events are still listed below.";
    default: return null;
  }
}
