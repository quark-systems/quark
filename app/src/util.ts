import type { TaskState } from "./api";
import { SigninMovedError } from "./api/client";

export const STATES: { id: TaskState; label: string; color: string }[] = [
  { id: "queued", label: "Queued", color: "var(--fg-faint)" },
  { id: "running", label: "Running", color: "var(--blue)" },
  { id: "needs_decision", label: "Needs decision", color: "var(--violet)" },
  { id: "blocked", label: "Blocked", color: "var(--red)" },
  { id: "paused", label: "Paused", color: "var(--yellow)" },
  { id: "in_review", label: "In review", color: "var(--yellow)" },
  { id: "done", label: "Done", color: "var(--green)" },
  { id: "failed", label: "Failed", color: "var(--red)" },
  { id: "cancelled", label: "Cancelled", color: "var(--fg-faint)" },
  { id: "unknown", label: "Unknown", color: "var(--fg-faint)" },
];
export const stateMeta = (s: TaskState) => STATES.find((x) => x.id === s) ?? STATES[STATES.length - 1];
/** Whether a worker may still run: not done, failed or cancelled. */
export const isActive = (s: TaskState) => s !== "done" && s !== "failed" && s !== "cancelled";

export function ago(ts: string | undefined | null): string {
  const t = ts ? Date.parse(ts) : NaN;
  if (!isFinite(t)) return "";
  const s = Math.max(0, Math.round((Date.now() - t) / 1000));
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.round(s / 60)}m ago`;
  if (s < 86400) return `${Math.round(s / 3600)}h ago`;
  return `${Math.round(s / 86400)}d ago`;
}

// The name a person answers decisions and reviews memory as, remembered per viewer.
const USER_KEY = "quark.user";
export function savedUser(): string {
  try { return localStorage.getItem(USER_KEY) ?? ""; } catch { return ""; }
}
export function saveUser(name: string) {
  try { localStorage.setItem(USER_KEY, name); } catch { /* storage unavailable */ }
}

export function errText(e: unknown): string {
  // A request that belonged to a previous sign-in says nothing about this one.
  if (e instanceof SigninMovedError) return "";
  return e instanceof Error ? e.message : String(e);
}

/** The worker the engine calls `name` (its branch is `quark/<name>`), when the app knows it. */
export function workerNamed<T extends { id: string; branch?: string | null }>(tasks: Record<string, T>, name: string): T | undefined {
  return tasks[name] ?? Object.values(tasks).find((t) => t.branch === name || t.branch?.endsWith("/" + name));
}
