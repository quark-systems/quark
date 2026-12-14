// The admin console: Quark Cloud's own web app for an org's Clusters, people, tools and settings,
// across all of the org's Clusters. Laid out as the "Admin console" boards: a left nav with the org
// and the signed-in person at its foot, and one page beside it.
import React, { useCallback, useEffect, useState } from "react";
import { Icon, type IconName } from "../ui/Icon";
import { You } from "./You";
import { api, SignedOut, type CloudOrg, type CloudUser } from "./api";
import { Mark } from "./parts";
import { ClusterPage } from "./ClusterPage";
import { clusterHref, pageHref, readRoute, type Page } from "./route";
import { Clusters } from "./Clusters";
import { People } from "./People";
import { Settings } from "./Settings";
import { ROLE_WORD, shownRole } from "./People";
import { Tools } from "./Tools";

const NEW_ORG = "__new_org";

/** The nav, with Settings for the org's admins only. */
const NAV: { page: Page; label: string; icon: IconName; admin?: boolean }[] = [
  { page: "clusters", label: "Projects", icon: "repository" },
  { page: "people", label: "People", icon: "id-card" },
  { page: "tools", label: "Tools", icon: "library" },
  { page: "settings", label: "Settings", icon: "shield-check", admin: true },
  { page: "you", label: "You", icon: "compass" },
];

export function Console() {
  const [route, setRoute] = useState(readRoute);
  const [me, setMe] = useState<{ user: CloudUser; orgs: CloudOrg[] } | null>(null);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    const onPop = () => setRoute(readRoute());
    addEventListener("popstate", onPop);
    return () => removeEventListener("popstate", onPop);
  }, []);
  const loadMe = useCallback(() => {
    api.me().then((m) => {
      // No org yet (new, or left or deleted their last): setting one up is on Quark Cloud's own page.
      if (m.orgs.length === 0) location.assign("/");
      else setMe(m);
    }).catch((e) => {
      if (e instanceof SignedOut) location.assign(location.pathname);
      else setErr(e instanceof Error ? e.message : String(e));
    });
  }, []);
  useEffect(loadMe, [loadMe]);

  const go = useCallback((page: Page, org: string | null) => {
    history.pushState(null, "", pageHref(page, org));
    setRoute({ page, org, cluster: null });
  }, []);
  const openCluster = useCallback((id: string, org: string | null) => {
    history.pushState(null, "", clusterHref(id, org));
    setRoute(readRoute());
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
  // A link to an org you aren't in says so, rather than quietly showing another org.
  const notIn = !!me && !!route.org && !orgs.some((o) => o.id === route.org);
  const org = notIn ? undefined : orgs.find((o) => o.id === route.org) ?? orgs.find((o) => o.role === "admin") ?? orgs[0];
  const fallback = orgs.find((o) => o.role === "admin") ?? orgs[0];
  useEffect(() => {
    if (!route.cluster) document.title = `${NAV.find((n) => n.page === route.page)?.label ?? "Console"} · Quark Cloud`;
  }, [route.page, route.cluster]);

  return (
    <div className="c-shell">
      <nav className="c-nav" aria-label="Quark Cloud">
        <div className="c-nav-head"><Mark />{org && <span className="label" style={{ marginLeft: "auto" }} data-testid="my-role">{ROLE_WORD[shownRole(org)]}</span>}</div>
        {NAV.filter((n) => !n.admin || org?.role === "admin").map((n) => (
          <a key={n.page} className="c-nav-item" aria-current={route.page === n.page ? "page" : undefined} {...link(n.page, org?.id ?? null)}>
            <Icon name={n.icon} size={16} />{n.label}
          </a>
        ))}
        <div className="c-nav-foot">
          <select aria-label="Org" value={org?.id ?? ""} data-testid="org-switcher" onChange={(e) => {
            if (e.target.value !== NEW_ORG) { go(route.page, e.target.value); return; }
            const name = window.prompt("Name the new org. You'll be its owner.")?.trim();
            if (!name) { e.target.value = org?.id ?? ""; return; }
            api.createOrg(name).then((o) => { loadMe(); go("settings", o.id); })
              .catch((x) => setErr(x instanceof Error ? x.message : String(x)));
          }}>
            {orgs.map((o) => <option key={o.id} value={o.id}>{o.name}</option>)}
            <option value={NEW_ORG}>New org…</option>
          </select>
          <span className="me">{me ? me.user.login ?? me.user.name : ""}</span>
        </div>
      </nav>
      <main className="c-main">
        {err && <div className="c-error" role="alert">{err}</div>}
        {!me && !err && <p className="ink-3">Loading…</p>}
        {notIn && route.page !== "you" && (
          <p className="ink-3" data-testid="not-in-org">You aren't in the org this link is for. Ask one of its admins to invite you
            {fallback && <>, or go to <a {...link(route.page, fallback.id)}>{fallback.name}</a></>}.</p>
        )}
        {me && !org && !notIn && <p className="ink-3">You aren't in an org yet. Open <a href="/">Quark Cloud</a> to make one.</p>}
        {me && org && route.page === "clusters" && !route.cluster && (
          <Clusters key={org.id} org={org} me={me.user.id} myName={me.user.name} href={(id) => clusterHref(id, org.id)} open={(id) => openCluster(id, org.id)} />
        )}
        {me && org && route.page === "clusters" && route.cluster && (
          <ClusterPage key={route.cluster} org={org} id={route.cluster} me={me.user.id} back={link(org.role === "admin" ? "settings" : "clusters", org.id)} />
        )}
        {me && org && route.page === "people" && <People key={org.id} org={org} me={me.user.id} />}
        {me && org && route.page === "settings" && org.role !== "admin" && (
          <Clusters key={org.id} org={org} me={me.user.id} myName={me.user.name} href={(id) => clusterHref(id, org.id)} open={(id) => openCluster(id, org.id)} />
        )}
        {me && org && route.page === "settings" && org.role === "admin" && <Settings key={org.id} org={org} tools={link("tools", org.id)}
          changed={(deleted) => { if (deleted) go("clusters", null); loadMe(); }}
          runtimes={<Clusters key={`rt-${org.id}`} view="runtimes" org={org} me={me.user.id} href={(id) => clusterHref(id, org.id)} open={(id) => openCluster(id, org.id)} />} />}
        {me && org && route.page === "tools" && <Tools key={org.id} org={org} me={me.user.id} />}
        {me && route.page === "you" && <You user={me.user} orgs={orgs} open={(id) => go("clusters", id)} changed={loadMe} />}
      </main>
    </div>
  );
}
