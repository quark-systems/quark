// Hash routes (`#/p/<project id>`), so the desktop app needs no server-side routing.
import { useSyncExternalStore } from "react";

// The route table: one line per screen, `name: pattern`. A `:param` segment
// captures a value; a trailing `?` makes it optional. A new screen adds a line
// here and one in `routes.tsx`.
export const ROUTES = {
  projects: "", // All projects: what needs you, open PRs, one card per project
  new: "new", // create a Project
  import: "import/:source?", // import Projects from another tool, optionally with its source chosen
  project: "p/:id", // the project's Agents tab: its coordinator, and the project panel beside it
  work: "p/:project/work", // the project's Work tab: one column per worker state
  issues: "p/:project/issues/:id?", // the project's Issues tab: its Beads issues, optionally with one selected
  pulls: "p/:project/prs/:id?", // the project's Pull requests tab: its PRs, or one of them
  decisions: "p/:project/decisions/:id?", // the project's Decisions tab: its decision log, optionally with one decision selected
  memory: "p/:project/memory/:id?", // the Project's memory, optionally with one proposal or entry selected
  library: "p/:project/library/:slug?", // the Project's library: its artifacts, or one of them at full width
  artifact: "p/:project/a/:slug", // one artifact, open in its project's Agents tab beside the coordinator
  sidechat: "p/:project/s/:chat", // one side chat, open in its project's Agents tab beside the coordinator
  dispatch: "p/:project/dispatch", // an older link to Settings › Dispatch
  overview: "p/:project/overview", // the Project dashboard's Overview tab: live status and what changed since you last looked
  settings: "p/:project/settings/:group?/:setting?", // Settings: one group of settings (General first), optionally with one setting outlined
  split: "p/:project/split", // the plan to split the project into teams: review it, apply it, undo it
  transfer: "p/:project/transfer", // the plan to hand work to another project, or to merge this one into it: review it, apply it, undo it
  metrics: "p/:project/metrics", // the Project dashboard's Metrics tab: how the work has gone
  automation: "p/:project/automation", // an older link to Settings › Notifications
  task: "t/:id", // one worker, open in its project's Agents tab
  inbox: "inbox/:id?", // the inbox: what needs you, what runs, what failed or finished; with a decision, the decision log with it open
  decisionlog: "decisions", // every project's decision log
  prs: "prs", // PR center
  libraries: "library", // the All projects library: every Project's artifacts, searchable
  pr: "pr/:id", // one pull request: checks, reviews, diff
  accounts: "accounts", // harness accounts, pools and quota
  defaults: "dispatch/:tab?", // Dispatch in the app menu: the app-wide dispatch rules every project follows until it has its own; :tab opens it on a tab, e.g. websearch
  connections: "connections/:id?", // Connections: every Quark this app can show, optionally with one's details open
  hosts: "hosts", // every host: health, telemetry, what runs there, worktree pools
  updates: "updates/:action?", // Quark updates: what's available, install, roll back, settings; `check` checks on open
  setup: "setup", // what this machine still needs before Quark can run a project, with fixes
  about: "about", // which Quark this is: the app, quarkd and Quark Cloud versions, and what changed since the release
  privacy: "privacy", // how much Quark shares (telemetry), and the events it recorded
  catalogue: "catalogue", // the component catalogue: every shared UI part with when to use it
  auditlog: "audit-log", // the Quark-wide audit log: admins only
  notfound: "notfound", // no page for this address: say so, with a way back
} as const;

type Param<S> = S extends `:${infer P}?` ? { [K in P]?: string } : S extends `:${infer P}` ? { [K in P]: string } : unknown;
type Params<S> = S extends `${infer A}/${infer B}` ? Param<A> & Params<B> : Param<S>;
type Flat<T> = { [K in keyof T]: T[K] };
type RouteName = keyof typeof ROUTES;

export type Route = { [N in RouteName]: Flat<{ name: N } & Params<(typeof ROUTES)[N]>> }[RouteName];

const segments = (pattern: string) => pattern.split("/").filter(Boolean);

/** The route `parts` matches, binding its params, or null. Extra trailing parts are ignored. */
function match(name: RouteName, parts: string[]): Route | null {
  const r: Record<string, string> = { name };
  const segs = segments(ROUTES[name]);
  for (let i = 0; i < segs.length; i++) {
    const seg = segs[i], part = parts[i];
    if (seg.startsWith(":")) {
      const optional = seg.endsWith("?");
      if (part === undefined) { if (optional) continue; return null; }
      r[seg.slice(1, optional ? -1 : undefined)] = part;
    } else if (seg !== part) {
      return null;
    }
  }
  return r as Route;
}

export function parseRoute(hash: string): Route {
  const parts = hash.replace(/^#\/?/, "").split("/").filter(Boolean).map(decodeURIComponent);
  // The most specific pattern wins, so `p/x/memory` is memory, not project.
  let best: Route | null = null, bestLen = 0;
  for (const name of Object.keys(ROUTES) as RouteName[]) {
    const len = segments(ROUTES[name]).length;
    if (len <= bestLen) continue;
    const r = match(name, parts);
    if (r) { best = r; bestLen = len; }
  }
  // No address is All projects; an address with no page is not found, so a
  // mistyped or stale link says so instead of opening the wrong page.
  return best ?? (parts.length ? { name: "notfound" } : { name: "projects" });
}

export function href(r: Route): string {
  const params = r as Record<string, string | undefined>;
  const parts: string[] = [];
  for (const seg of segments(ROUTES[r.name])) {
    if (!seg.startsWith(":")) { parts.push(seg); continue; }
    const v = params[seg.slice(1).replace(/\?$/, "")];
    if (v === undefined) break;
    parts.push(encodeURIComponent(v));
  }
  return "#/" + parts.join("/");
}

export function go(r: Route) { location.hash = href(r); }

const hasWindow = typeof window !== "undefined";
let current = parseRoute(hasWindow ? location.hash : "");
const ls = new Set<() => void>();
if (hasWindow) window.addEventListener("hashchange", () => { current = parseRoute(location.hash); ls.forEach((l) => l()); });

export function useRoute(): Route {
  return useSyncExternalStore((l) => { ls.add(l); return () => ls.delete(l); }, () => current);
}
