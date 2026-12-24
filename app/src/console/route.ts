// The console's pages live under /console/: /console/ (Home), /console/projects, /console/people,
// /console/agents, /console/connections, /console/usage, /console/updates (everyone), /console/settings and /console/account, with the org in ?org=.
// The instance admin's pages (the Quark Cloud Platform scope, for deployment admins only) are under /console/instance:
// Overview, /fleet, /alarms and /access (who may sign in to this Quark Cloud; /console/sign-in is its old address).
// /console/instance/fleet/<id> is one runtime's map.
// Plain history navigation, so a page can be linked and reloaded. Addresses from before the
// redesign still open the page that took their place: /console/tools is Agents, /console/you is
// Your account, and a runtime's old page (/console/projects/<id>, /console/clusters/<id>) is under
// Usage, the one place a runtime is named.
export type Page = "home" | "projects" | "people" | "agents" | "connections" | "usage" | "updates" | "settings" | "account"
  | "instance" | "instance-fleet" | "instance-alarms" | "instance-access";
export const PAGES: Page[] = ["home", "projects", "people", "agents", "connections", "usage", "updates", "settings", "account"];

/** The instance admin's pages: the whole Quark Cloud, every org. Only deployment admins see them. */
export const INSTANCE_PAGES: Page[] = ["instance", "instance-fleet", "instance-alarms", "instance-access"];
const INSTANCE_PATH: Record<string, Page> = { "": "instance", fleet: "instance-fleet", alarms: "instance-alarms", access: "instance-access" };

export function isInstancePage(p: Page): boolean { return INSTANCE_PAGES.includes(p); }

/** The pages only an org's admins and owners see. A member is never shown a page they can't use. */
export const ADMIN_PAGES: Page[] = ["people", "agents", "connections", "usage", "settings"];

export interface Route { page: Page; org: string | null; runtime: string | null }

const OLD: Record<string, Page> = { clusters: "projects", tools: "agents", you: "account", "sign-in": "instance-access" };

const ID = /^[A-Za-z0-9_-]+$/;

export function readRoute(loc: { pathname: string; search: string } = location): Route {
  const [first = "", id, rest] = loc.pathname.replace(/^\/console\/?/, "").split("/");
  const org = new URLSearchParams(loc.search).get("org");
  if (first === "instance") {
    const page = INSTANCE_PATH[id ?? ""] ?? "instance";
    return { page, org, runtime: page === "instance-fleet" && rest && ID.test(rest) ? rest : null };
  }
  const named: string = OLD[first] ?? first;
  const page: Page = (PAGES as string[]).includes(named) || (INSTANCE_PAGES as string[]).includes(named) ? (named as Page) : "home";
  const runtime = (page === "projects" || page === "usage") && id && ID.test(id) ? id : null;
  return { page: runtime ? "usage" : page, org, runtime };
}

export function pageHref(page: Page, org: string | null): string {
  const path = page === "home" ? "/console/" : page === "instance" ? "/console/instance"
    : isInstancePage(page) ? `/console/instance/${page.slice("instance-".length)}` : `/console/${page}`;
  return org ? `${path}?org=${encodeURIComponent(org)}` : path;
}

/** One runtime's page, under Usage. */
export function runtimeHref(id: string, org: string | null): string {
  const path = `/console/usage/${encodeURIComponent(id)}`;
  return org ? `${path}?org=${encodeURIComponent(org)}` : path;
}

/** One runtime's map, for the instance admin. */
export function fleetRuntimeHref(id: string, org: string | null): string {
  const path = `/console/instance/fleet/${encodeURIComponent(id)}`;
  return org ? `${path}?org=${encodeURIComponent(org)}` : path;
}

/** The address a route is known by now, so an old link is rewritten once it has been read. */
export function routeHref(r: Route): string {
  return r.runtime ? (r.page === "instance-fleet" ? fleetRuntimeHref : runtimeHref)(r.runtime, r.org) : pageHref(r.page, r.org);
}

/** Where someone lands when they ask for a page their role doesn't have: Home. */
/** The instance pages are the deployment admins' alone, whatever their role in the org. */
export function pageFor(page: Page, admin: boolean, deploymentAdmin = false): Page {
  if (isInstancePage(page)) return deploymentAdmin ? page : "home";
  return !admin && ADMIN_PAGES.includes(page) ? "home" : page;
}
