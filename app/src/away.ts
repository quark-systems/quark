// When you were last here, so All projects can say what happened while you were away. A heartbeat
// remembers the last moment a window was in use (visible, with input lately); coming back after a gap
// fixes the stretch you missed, and it stays until you mark it as read, however often you reload.
import { useSyncExternalStore } from "react";
import { IN_USE_FOR, inUse, PING_EVERY } from "./activity";
import { onConnectionChange } from "./api/client";
import { scopedKey } from "./connections";

/** The stretch you missed, as ISO times. */
export interface Away { from: string; to: string }

/** A shorter gap is a coffee, not an absence. It exceeds IN_USE_FOR, since the heartbeat outlives the last input by that much. */
export const AWAY_AFTER = 30 * 60_000;

/** The stretch to show on coming back at `now`: an unread one grows to now, a long enough gap starts one. */
export function comeBack(lastHere: number | null, unread: Away | null, now: number): Away | null {
  if (lastHere === null || now - lastHere < AWAY_AFTER) return unread;
  return { from: unread?.from ?? new Date(lastHere).toISOString(), to: new Date(now).toISOString() };
}

const hereKey = () => scopedKey("lastHere");
const awayKey = () => scopedKey("away");

function readHere(): number | null {
  try { const n = Number(localStorage.getItem(hereKey()) ?? NaN); return Number.isFinite(n) ? n : null; } catch { return null; }
}
function readAway(): Away | null {
  try {
    const v = JSON.parse(localStorage.getItem(awayKey()) ?? "null") as Away | null;
    return v && Number.isFinite(Date.parse(v.from)) && Number.isFinite(Date.parse(v.to)) ? v : null;
  } catch { return null; }
}

let away: Away | null = typeof localStorage === "undefined" ? null : readAway();
const ls = new Set<() => void>();

function setAway(next: Away | null) {
  away = next;
  try { if (next) localStorage.setItem(awayKey(), JSON.stringify(next)); else localStorage.removeItem(awayKey()); } catch { /* not remembered */ }
  ls.forEach((l) => l());
}

/** The stretch you missed and have not marked as read, or null. */
export function useAway(): Away | null {
  return useSyncExternalStore((l) => { ls.add(l); return () => ls.delete(l); }, () => away);
}
export function markAwayRead() { setAway(null); }

/** Notes that someone is here now, first settling whether they were away. */
function here() {
  const now = Date.now();
  const next = comeBack(readHere(), readAway(), now);
  if (next?.from !== away?.from || next?.to !== away?.to) setAway(next);
  try { localStorage.setItem(hereKey(), String(now)); } catch { /* not remembered */ }
}

/** Starts the heartbeat. Input after a gap counts as coming back, so a window left open overnight recaps too. */
export function startAwayWatch() {
  if (typeof window === "undefined") return;
  let lastInput = Date.now(), lastBeat = 0;
  const visible = () => document.visibilityState === "visible";
  const beat = () => { if (inUse(Date.now(), lastInput, visible())) { lastBeat = Date.now(); here(); } };
  const input = () => { lastInput = Date.now(); if (lastInput - lastBeat > IN_USE_FOR) beat(); };
  for (const e of ["pointerdown", "keydown", "wheel", "touchstart"]) window.addEventListener(e, input, { passive: true, capture: true });
  document.addEventListener("visibilitychange", () => { if (visible()) input(); });
  onConnectionChange(() => { away = readAway(); beat(); ls.forEach((l) => l()); });
  beat();
  window.setInterval(beat, PING_EVERY);
}
