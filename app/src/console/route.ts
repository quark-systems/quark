// The console's pages live under /console/: /console/ (Home), /console/projects, /console/people,
// /console/agents, /console/connections, /console/usage, /console/updates (everyone), /console/settings and /console/account, with the org in ?org=.
// /console/sign-in is the deployment's own (who may sign in to this Quark Cloud), for its deployment admins only.
// Plain history navigation, so a page can be linked and reloaded. Addresses from before the
// redesign still open the page that took their place: /console/tools is Agents, /console/you is
// Your account, and a runtime's old page (/console/projects/<id>, /console/clusters/<id>) is under
// Usage, the one place a runtime is named.
export type Page = "home" | "projects" | "people" | "agents" | "connections" | "usage" | "updates" | "settings" | "account" | "sign-in";
export const PAGES: Page[] = ["home", "projects", "people", "agents", "connections", "usage", "updates", "settings", "account", "sign-in"];

/** The pages only an org's admins and owners see. A member is never shown a page they can't use. */
export const ADMIN_PAGES: Page[] = ["people", "agents", "connections", "usage", "settings"];

export interface Route { page: Page; org: string | null; runtime: string | null }

const OLD: Record<string, Page> = { clusters: "projects", tools: "agents", you: "account" };

export function readRoute(loc: { pathname: string; search: string } = location): Route {
  const [first = "", id] = loc.pathname.replace(/^\/console\/?/, "").split("/");
  const org = new URLSearchParams(loc.search).get("org");
  const named: string = OLD[first] ?? first;
  const page: Page = (PAGES as string[]).includes(named) ? (named as Page) : "home";
  const runtime = (page === "projects" || page === "usage") && id && /^[A-Za-z0-9_-]+$/.test(id) ? id : null;
  return { page: runtime ? "usage" : page, org, runtime };
}

export function pageHref(page: Page, org: string | null): string {
  const path = page === "home" ? "/console/" : `/console/${page}`;
  return org ? `${path}?org=${encodeURIComponent(org)}` : path;
}

/** One runtime's page, under Usage. */
export function runtimeHref(id: string, org: string | null): string {
  const path = `/console/usage/${encodeURIComponent(id)}`;
  return org ? `${path}?org=${encodeURIComponent(org)}` : path;
}

/** The address a route is known by now, so an old link is rewritten once it has been read. */
export function routeHref(r: Route): string {
  return r.runtime ? runtimeHref(r.runtime, r.org) : pageHref(r.page, r.org);
}

/** Where someone lands when they ask for a page their role doesn't have: Home. */
/** The Sign-in page is the deployment admins' alone, whatever their role in the org. */
export function pageFor(page: Page, admin: boolean, deploymentAdmin = false): Page {
  if (page === "sign-in") return deploymentAdmin ? page : "home";
  return !admin && ADMIN_PAGES.includes(page) ? "home" : page;
}
