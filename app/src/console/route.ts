// The console's pages live under /console/: /console/ (Clusters), /console/people, …, with the org
// in ?org=. Plain history navigation, so a page can be linked and reloaded.
export type Page = "clusters" | "people" | "projects" | "tools" | "settings";
export const PAGES: Page[] = ["projects", "clusters", "people", "tools", "settings"];

export function readRoute(loc: { pathname: string; search: string } = location): { page: Page; org: string | null } {
  const rest = loc.pathname.replace(/^\/console\/?/, "").split("/")[0];
  const page = (PAGES as string[]).includes(rest) ? (rest as Page) : "clusters";
  return { page, org: new URLSearchParams(loc.search).get("org") };
}

export function pageHref(page: Page, org: string | null): string {
  const path = page === "clusters" ? "/console/" : `/console/${page}`;
  return org ? `${path}?org=${encodeURIComponent(org)}` : path;
}
