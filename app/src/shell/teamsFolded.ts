// Which program offices have their teams folded away in the left list. Remembered in this browser only.
import { useSyncExternalStore } from "react";
import { scopedKey } from "../connections";
import { onConnectionChange } from "../api/client";

const key = () => scopedKey("teamsFolded");

function read(): string[] {
  try {
    const v = JSON.parse(localStorage.getItem(key()) ?? "[]");
    return Array.isArray(v) ? v : [];
  } catch { return []; }
}

let folded: string[] = typeof localStorage === "undefined" ? [] : read();
const ls = new Set<() => void>();
// Another connection has its own Projects.
onConnectionChange(() => { folded = read(); ls.forEach((l) => l()); });

export function setTeamsFolded(office: string, on: boolean) {
  folded = on ? [...new Set([...folded, office])] : folded.filter((x) => x !== office);
  try { localStorage.setItem(key(), JSON.stringify(folded)); } catch { /* not remembered */ }
  ls.forEach((l) => l());
}

export function useTeamsFolded(office: string): boolean {
  return useSyncExternalStore((l) => { ls.add(l); return () => ls.delete(l); }, () => folded.includes(office));
}
