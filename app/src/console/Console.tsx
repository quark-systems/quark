// The admin console: Quark Cloud's own web app for an org's Clusters, people, tools and settings,
// across all of the org's Clusters. Laid out as the "Admin console" boards: a left nav with the org
// and the signed-in person at its foot, and one page beside it.
import React, { useCallback, useEffect, useState } from "react";
import { Icon, type IconName } from "../ui/Icon";
import { api, SignedOut, type CloudOrg, type CloudUser } from "./api";
import { Mark } from "./parts";
import { pageHref, readRoute, type Page } from "./route";
import { Clusters } from "./Clusters";
import { People } from "./People";

const NAV: { page: Page; label: string; icon: IconName }[] = [
  { page: "projects", label: "Projects", icon: "repository" },
  { page: "clusters", label: "Clusters", icon: "cloud" },
  { page: "people", label: "People", icon: "id-card" },
  { page: "tools", label: "Tools", icon: "library" },
  { page: "settings", label: "Settings", icon: "shield-check" },
];

const LATER: Record<"projects" | "tools" | "settings", string> = {
  projects: "Every project in the org's Clusters, with who works on it. Coming next.",
  tools: "The tools catalog: what agents in the org's Clusters may use. Coming with phase 7.",
  settings: "The org's rules (Clusters per person, sizes, sleep), sign-in, agents for everyone, and usage. Coming next.",
};

export function Console() {
  const [route, setRoute] = useState(readRoute);
  const [me, setMe] = useState<{ user: CloudUser; orgs: CloudOrg[] } | null>(null);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    const onPop = () => setRoute(readRoute());
    addEventListener("popstate", onPop);
    return () => removeEventListener("popstate", onPop);
  }, []);
  useEffect(() => {
    api.me().then(setMe).catch((e) => {
      if (e instanceof SignedOut) location.assign(location.pathname);
      else setErr(e instanceof Error ? e.message : String(e));
    });
  }, []);

  const go = useCallback((page: Page, org: string | null) => {
    history.pushState(null, "", pageHref(page, org));
    setRoute({ page, org });
  }, []);
  const link = (page: Page, org: string | null) => ({
    href: pageHref(page, org),
    onClick: (e: React.MouseEvent) => {
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
      e.preventDefault();
      go(page, org);
    },
  });

  const orgs = me?.orgs ?? [];
  const org = orgs.find((o) => o.id === route.org) ?? orgs.find((o) => o.role === "admin") ?? orgs[0];
  useEffect(() => { document.title = `${NAV.find((n) => n.page === route.page)?.label ?? "Console"} · Quark Cloud`; }, [route.page]);

  return (
    <div className="c-shell">
      <nav className="c-nav" aria-label="Quark Cloud">
        <div className="c-nav-head"><Mark /><span className="label" style={{ marginLeft: "auto" }}>Admin</span></div>
        {NAV.map((n) => (
          <a key={n.page} className="c-nav-item" aria-current={route.page === n.page ? "page" : undefined} {...link(n.page, org?.id ?? null)}>
            <Icon name={n.icon} size={16} />{n.label}
          </a>
        ))}
        <div className="c-nav-foot">
          {orgs.length > 1 ? (
            <select aria-label="Org" value={org?.id ?? ""} onChange={(e) => go(route.page, e.target.value)}>
              {orgs.map((o) => <option key={o.id} value={o.id}>{o.name}</option>)}
            </select>
          ) : <span className="ink-2">{org?.name ?? ""}</span>}
          <span className="me">{me ? me.user.login ?? me.user.name : ""}</span>
        </div>
      </nav>
      <main className="c-main">
        {err && <div className="c-error" role="alert">{err}</div>}
        {!me && !err && <p className="ink-3">Loading…</p>}
        {me && !org && <p className="ink-3">You aren't in an org yet. Open <a href="/">Quark Cloud</a> to make one.</p>}
        {me && org && route.page === "clusters" && <Clusters key={org.id} org={org} />}
        {me && org && route.page === "people" && <People key={org.id} org={org} me={me.user.id} />}
        {me && org && (route.page === "projects" || route.page === "tools" || route.page === "settings") && (
          <>
            <header className="c-head"><h1 className="title">{NAV.find((n) => n.page === route.page)!.label}</h1></header>
            <p className="ink-3" style={{ maxWidth: 640 }}>{LATER[route.page]}</p>
          </>
        )}
      </main>
    </div>
  );
}
