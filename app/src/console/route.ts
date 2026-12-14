// The console's pages live under /console/: /console/ (Clusters), /console/clusters/<id> (one
// Cluster), /console/people, …, with the org in ?org=. Plain history navigation, so a page can be
// linked and reloaded.
export type Page = "clusters" | "people" | "projects" | "tools" | "settings" | "you";
export const PAGES: Page[] = ["projects", "clusters", "people", "tools", "settings", "you"];

export interface Route { page: Page; org: string | null; cluster: string | null }

export function readRoute(loc: { pathname: string; search: string } = location): Route {
  const [rest, id] = loc.pathname.replace(/^\/console\/?/, "").split("/");
  const page = (PAGES as string[]).includes(rest) ? (rest as Page) : "clusters";
  const cluster = page === "clusters" && id && /^[A-Za-z0-9_-]+$/.test(id) ? id : null;
  return { page, org: new URLSearchParams(loc.search).get("org"), cluster };
}

export function pageHref(page: Page, org: string | null): string {
  const path = page === "clusters" ? "/console/" : `/console/${page}`;
  return org ? `${path}?org=${encodeURIComponent(org)}` : path;
}

/** One Cluster's page. */
export function clusterHref(id: string, org: string | null): string {
  const path = `/console/clusters/${encodeURIComponent(id)}`;
  return org ? `${path}?org=${encodeURIComponent(org)}` : path;
}
