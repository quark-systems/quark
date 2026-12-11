// The Agents tab's project panel, per project: which fixed tab was last open (Work, Needs you,
// PRs, Activity, Chats), which workers, library artifacts and side chats are open as tabs beside them, and whether an
// open worker is expanded to the full width. Remembered in this browser only; a worker in the URL is always open.
import { useSyncExternalStore } from "react";
import { scopedKey } from "../connections";
import { onConnectionChange } from "../api/client";

export type PanelTab = "work" | "needs" | "prs" | "activity" | "chats";
export const PANEL_TABS: PanelTab[] = ["work", "needs", "prs", "activity", "chats"];

export type PanelState = { tab: PanelTab; workers: string[]; expanded: boolean; artifacts: string[]; sideChats: string[] };

const key = () => scopedKey("projectPanel");
const MAX_OPEN = 8;
const EMPTY: PanelState = { tab: "work", workers: [], expanded: false, artifacts: [], sideChats: [] };

type All = Record<string, PanelState>;

function read(): All {
  try {
    const v = JSON.parse(localStorage.getItem(key()) ?? "{}");
    if (!v || typeof v !== "object") return {};
    // States remembered before a field existed get its default, so every reader sees whole states.
    return Object.fromEntries(Object.entries(v as All).map(([pid, s]) => [pid, { ...EMPTY, ...s, artifacts: Array.isArray(s?.artifacts) ? s.artifacts : [], sideChats: Array.isArray(s?.sideChats) ? s.sideChats : [] }]));
  } catch { return {}; }
}

let all: All = typeof localStorage === "undefined" ? {} : read();
const ls = new Set<() => void>();
// Another connection has its own Projects and so its own panels.
onConnectionChange(() => { all = read(); ls.forEach((l) => l()); });

function write(pid: string, next: PanelState) {
  all = { ...all, [pid]: next };
  try { localStorage.setItem(key(), JSON.stringify(all)); } catch { /* not remembered */ }
  ls.forEach((l) => l());
}

export function panelState(pid: string): PanelState {
  const s = all[pid];
  if (!s) return EMPTY;
  return {
    tab: PANEL_TABS.includes(s.tab) ? s.tab : "work", workers: Array.isArray(s.workers) ? s.workers : [], expanded: !!s.expanded,
    artifacts: Array.isArray(s.artifacts) ? s.artifacts : [],
    sideChats: Array.isArray(s.sideChats) ? s.sideChats : [],
  };
}

export function usePanel(pid: string): PanelState {
  return useSyncExternalStore((l) => { ls.add(l); return () => ls.delete(l); }, () => all[pid] ?? EMPTY);
}

/** Open `id` as a tab: newest last, the oldest dropped past the limit. */
export function withWorker(workers: string[], id: string): string[] {
  if (workers.includes(id)) return workers;
  const next = [...workers, id];
  return next.length > MAX_OPEN ? next.slice(next.length - MAX_OPEN) : next;
}

/** The tab to show after closing `id` while it was showing: its right neighbour, else its left, else none. */
export function afterClose(workers: string[], id: string): string | null {
  const i = workers.indexOf(id);
  if (i < 0) return null;
  return workers[i + 1] ?? workers[i - 1] ?? null;
}

export function openWorker(pid: string, id: string) {
  const s = panelState(pid);
  const workers = withWorker(s.workers, id);
  if (workers !== s.workers) write(pid, { ...s, workers });
}

export function closeWorker(pid: string, id: string) {
  const s = panelState(pid);
  write(pid, { ...s, workers: s.workers.filter((w) => w !== id) });
}

/** Open a library artifact (by slug) as a tab, after the same rules as a worker. */
export function openArtifact(pid: string, slug: string) {
  const s = panelState(pid);
  const artifacts = withWorker(s.artifacts, slug);
  if (artifacts !== s.artifacts) write(pid, { ...s, artifacts });
}

export function closeArtifact(pid: string, slug: string) {
  const s = panelState(pid);
  write(pid, { ...s, artifacts: s.artifacts.filter((a) => a !== slug) });
}

/** Open a side chat as a tab, after the same rules as a worker. */
export function openSideChat(pid: string, id: string) {
  const s = panelState(pid);
  const sideChats = withWorker(s.sideChats, id);
  if (sideChats !== s.sideChats) write(pid, { ...s, sideChats });
}

export function closeSideChat(pid: string, id: string) {
  const s = panelState(pid);
  write(pid, { ...s, sideChats: s.sideChats.filter((c) => c !== id) });
}

export function setPanelTab(pid: string, tab: PanelTab) {
  write(pid, { ...panelState(pid), tab });
}

export function setExpanded(pid: string, expanded: boolean) {
  write(pid, { ...panelState(pid), expanded });
}
