// Whether the Web search section is offered (Dispatch tab, palette, Project
// Settings row). One shared answer: asked once per connection and sign-in,
// forgotten when either changes, and a late answer from a former one counts
// for nothing. A 404/405/403/501 or a hidden state decides "not offered";
// any other failure decides nothing, so the former answer stands.
import { useSyncExternalStore } from "react";
import { api, connectionId, onConnectionChange } from "./api";
import { ApiError, NotAvailable } from "./api/client";
import { getState, subscribe } from "./store";
import { webSearchVisibility } from "./webSearchWords";

let cached: { conn: string; epoch: number; offered: boolean } | null = null;
let probing: Promise<boolean | null> | null = null;
let probingKey: string | null = null;
let lastEpoch = getState().authEpoch;
const listeners = new Set<() => void>();
const emit = () => listeners.forEach((l) => l());

export function forgetWebSearchOffer() {
  cached = null;
  probing = null;
  probingKey = null;
  emit();
}

if (typeof window !== "undefined") {
  onConnectionChange(() => forgetWebSearchOffer());
  subscribe(() => {
    const epoch = getState().authEpoch;
    if (epoch !== lastEpoch) { lastEpoch = epoch; forgetWebSearchOffer(); }
  });
}

const keyNow = () => `${connectionId()}#${getState().authEpoch}`;

/** Whether an answer decides the question: a missing route or a refusal. */
function decisive(e: unknown): boolean {
  if (e instanceof NotAvailable) return true;
  return e instanceof ApiError && [403, 404, 405, 501].includes(e.status);
}

export function probeWebSearchOffered(): Promise<boolean | null> {
  const key = keyNow();
  if (probing && probingKey === key) return probing;
  const mine = api.webSearch()
    .then((s) => webSearchVisibility(s) !== "hidden")
    .catch((e: unknown) => (decisive(e) ? false : null))
    .then((offered) => {
      if (offered !== null && keyNow() === key) {
        cached = { conn: connectionId(), epoch: getState().authEpoch, offered };
        emit();
      }
      return offered;
    });
  probing = mine;
  probingKey = key;
  void mine.finally(() => { if (probing === mine) { probing = null; probingKey = null; } });
  return mine;
}

/** The remembered answer, or null when unknown or from a former sign-in. */
export function useWebSearchOffered(): boolean | null {
  return useSyncExternalStore(
    (l) => { listeners.add(l); return () => { listeners.delete(l); }; },
    () => (cached && cached.conn === connectionId() && cached.epoch === getState().authEpoch ? cached.offered : null),
    () => null,
  );
}
