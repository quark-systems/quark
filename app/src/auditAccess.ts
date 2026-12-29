// Whether to offer the Audit log page (menu and palette). The app makes no
// request for this on start. When the app menu or palette opens, one light
// request (GET /v1/audit-log/settings) decides: a 200 means this person may
// read the log (admin on Quark Cloud; full access elsewhere), a 403, 501 or
// 404 means no entry is offered. Any other failure (500, network) is not
// remembered, so the former answer stands. Until a fresh answer arrives the
// former one is shown, but only for the same sign-in: a sign-in ending or
// beginning again forgets it. One shared source for menu and palette.
import { useSyncExternalStore } from "react";
import { api, connectionId, onConnectionChange } from "./api";
import { ApiError, NotAvailable } from "./api/client";
import { getState, subscribe } from "./store";

let cached: { conn: string; epoch: number; can: boolean } | null = null;
let probing: Promise<boolean | null> | null = null;
let probingKey: string | null = null;
let lastEpoch = getState().authEpoch;
const listeners = new Set<() => void>();
const emit = () => listeners.forEach((l) => l());

export function forgetAuditAccess() {
  cached = null;
  probing = null;
  probingKey = null;
  emit();
}

if (typeof window !== "undefined") {
  onConnectionChange(() => forgetAuditAccess());
  // A sign-in ending or beginning again forgets the answer: it was this
  // sign-in's, not the connection's. Checked on every store change.
  subscribe(() => {
    const epoch = getState().authEpoch;
    if (epoch !== lastEpoch) { lastEpoch = epoch; forgetAuditAccess(); }
  });
}

const keyNow = () => `${connectionId()}#${getState().authEpoch}`;

/** Whether an answer decides the question: 200, 403, 501 or 404. */
function decisive(e: unknown): boolean {
  if (e instanceof NotAvailable) return true; // 404 / 405: no route
  return e instanceof ApiError && [403, 501, 404].includes(e.status);
}

/** Ask again. Called on each menu or palette opening; an answer still under
 * way for this connection and sign-in is shared, and a late answer from a
 * former sign-in is dropped. */
export function probeAuditAccess(): Promise<boolean | null> {
  const key = keyNow();
  if (probing && probingKey === key) return probing;
  const mine = api.auditLogSettings()
    .then(() => true)
    .catch((e: unknown) => (decisive(e) ? false : null))
    .then((can) => {
      if (can !== null && keyNow() === key) {
        cached = { conn: connectionId(), epoch: getState().authEpoch, can };
        emit();
      }
      return can;
    });
  probing = mine;
  probingKey = key;
  // Only clear if this is still the current probe: a newer probe's
  // `finally` must not clear it, and an old one must not clear a new one.
  void mine.finally(() => { if (probing === mine) { probing = null; probingKey = null; } });
  return mine;
}

/** The remembered answer, or null when unknown or from a former sign-in.
 * This hook asks for nothing: the menu asks in onOpen and the palette
 * (which only mounts when opened) asks on mount. */
export function useAuditAccess(): boolean | null {
  return useSyncExternalStore(
    (l) => { listeners.add(l); return () => { listeners.delete(l); }; },
    () => (cached && cached.conn === connectionId() && cached.epoch === getState().authEpoch ? cached.can : null),
    () => null,
  );
}
