// The console's pages live under /console/: /console/ (Projects), /console/projects/<id> (one
// Project), /console/people, …, with the org in ?org=. Plain history navigation, so a page can be
// linked and reloaded. A Project is one runtime (internally a data plane, "clusters" in the API);
// /console/clusters/<id> links from before the rename still open it.
export type Page = "clusters" | "people" | "tools" | "settings" | "you";
export const PAGES: Page[] = ["clusters", "people", "tools", "settings", "you"];

export interface Route { page: Page; org: string | null; cluster: string | null }

export function readRoute(loc: { pathname: string; search: string } = location): Route {
  const [first, id] = loc.pathname.replace(/^\/console\/?/, "").split("/");
  const rest = first === "projects" ? "clusters" : first;
  const page = (PAGES as string[]).includes(rest) ? (rest as Page) : "clusters";
  const cluster = page === "clusters" && id && /^[A-Za-z0-9_-]+$/.test(id) ? id : null;
  return { page, org: new URLSearchParams(loc.search).get("org"), cluster };
}

export function pageHref(page: Page, org: string | null): string {
  const path = page === "clusters" ? "/console/" : `/console/${page}`;
  return org ? `${path}?org=${encodeURIComponent(org)}` : path;
}

/** One Project's page. */
export function clusterHref(id: string, org: string | null): string {
  const path = `/console/projects/${encodeURIComponent(id)}`;
  return org ? `${path}?org=${encodeURIComponent(org)}` : path;
}
