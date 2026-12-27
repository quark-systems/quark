// What to say about a connection: one word with a dot, and the line under its name. The window's
// own connection is read live from the store; the others say what was last seen of them.
import { useEffect, useMemo, useReducer, useRef } from "react";
import { type Connection, currentConnection, listConnections, onConnectionsChanged } from "../connections";
import { connectionId } from "../api/client";
import { useStore, type AppState } from "../store";

export type ConnectionTone = "ready" | "busy" | "failed" | "needs-you" | "idle";
export interface ConnectionStatus { tone: ConnectionTone; word: string }

const projectsLine = (n: number) => (n === 1 ? "1 project" : `${n} projects`);

/** What was last seen of a connection this window is not showing. */
export function lastSeen(c: Connection): ConnectionStatus {
  const s = c.state;
  if (s?.signed_in === false) return { tone: "needs-you", word: "Signed out" };
  if (s?.last_error) return { tone: "failed", word: "Can't reach it" };
  if (s?.asleep) return { tone: "idle", word: "Asleep" };
  if (s?.projects !== undefined) return { tone: "ready", word: projectsLine(s.projects) };
  return s?.updated_at ? { tone: "ready", word: "Ready" } : { tone: "idle", word: "Not opened yet" };
}

/** What the window sees of its own connection now. */
export function liveStatus(s: Pick<AppState, "authExpired" | "asleep" | "saving" | "connected" | "health" | "error">, projects: number): ConnectionStatus {
  if (s.authExpired) return { tone: "needs-you", word: "Signed out" };
  if (s.asleep) return { tone: "idle", word: "Asleep" };
  if (s.saving) return { tone: "busy", word: "Saving a snapshot…" };
  if (s.connected) return { tone: "ready", word: projectsLine(projects) };
  if (s.health) return { tone: "failed", word: "Reconnecting…" };
  return s.error ? { tone: "failed", word: "Can't reach it" } : { tone: "busy", word: "Connecting…" };
}

/** The line under a connection's name: what it is, then how it is. */
export function statusLine(c: Connection, s: ConnectionStatus): string {
  return c.kind === "cloud" ? `Quark Cloud · ${s.word}` : s.word;
}

export interface ShownConnection { c: Connection; status: ConnectionStatus; current: boolean }

/** Every connection with its status, the window's own live. */
export function useConnections(): { list: ShownConnection[]; current: ShownConnection } {
  const [version, changed] = useReducer((n: number) => n + 1, 0);
  useEffect(() => onConnectionsChanged(changed), []);
  const authExpired = useStore((s) => s.authExpired);
  const asleep = useStore((s) => s.asleep);
  const saving = useStore((s) => s.saving);
  const connected = useStore((s) => s.connected);
  const health = useStore((s) => s.health);
  const error = useStore((s) => s.error);
  const projects = useStore((s) => Object.values(s.projects).filter((p) => !p.archived_at).length);
  const id = connectionId();
  const down = useDown();
  return useMemo(() => {
    // While it keeps trying, the error clears for a moment each time; the status should not blink with it.
    const live = down === "down" ? { tone: "failed" as const, word: "Can't reach it" }
      : liveStatus({ authExpired, asleep, saving, connected, health, error }, projects);
    const list = listConnections().map((c) => ({ c, current: c.id === id, status: c.id === id ? live : lastSeen(c) }));
    const current = list.find((x) => x.current) ?? { c: currentConnection(), current: true, status: live };
    return { list, current };
  }, [version, id, authExpired, asleep, saving, connected, health, error, projects, down]);
}

/** Screens that say something without the window's connection. */
export const APART = new Set(["connections", "about", "updates", "catalogue", "notfound"]);

export type Down = "down" | "signed_out" | "needs_code";

/**
 * Whether this window has nothing to show because its connection doesn't answer, is signed
 * out, or needs a code to sign this device in. It holds between tries (each one starts from a clean store) until something answers or
 * the window moves to another connection.
 */
export function useDown(): Down | null {
  const authExpired = useStore((s) => s.authExpired);
  const codeNeeded = useStore((s) => s.codeNeeded);
  const asleep = useStore((s) => s.asleep);
  const loaded = useStore((s) => !!s.health || s.connected);
  const error = useStore((s) => s.error);
  const id = connectionId();
  const held = useRef<{ id: string; down: Down | null }>({ id, down: null });
  if (held.current.id !== id) held.current = { id, down: null };
  if (loaded || asleep) held.current.down = null;
  else if (authExpired) held.current.down = codeNeeded ? "needs_code" : "signed_out";
  else if (error) held.current.down = "down";
  return held.current.down;
}

/** Where to go back to, when the window shows something else: this computer,
 *  or the page's own origin. The latter is a verify-quark run's daemon
 *  (served through the app server); "This computer" there is the real
 *  quarkd on 7380, which the run's guard refuses, so it is not a way back. */
export function wayBack(current: string): Connection | null {
  const list = listConnections().filter((c) => c.id !== current);
  return list.find((c) => c.address.replace(/\/$/, "") === location.origin)
    ?? list.find((c) => c.id === "local")
    ?? null;
}
