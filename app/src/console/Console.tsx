// The console: Quark Cloud's own web app for an org. The org is the frame (its switcher sits at
// the top of the nav) and the person is separate (their row sits at the foot). The nav shows only
// the pages the person's role can use: a member sees Home and Projects; admins and owners also
// see People, Agents, Connections, Usage and Org settings. Deployment admins also have a second
// scope, the Quark Cloud Platform (in the org menu, under Instance admin): Overview, Fleet, Alarms and
// Access, which cover every org on this Quark Cloud.
import React, { useCallback, useEffect, useState } from "react";
import { Banner, ProductMark, Button, Dialog, Field, Icon, Menu, PersonMark, QuarkLoader, ScopeMark, ScopeStrip, Spinner, StatePill, TextInput, cx, type IconName, type MenuGroup } from "../ui";
import { setThemePreference, useThemePreference, type ThemePreference } from "../theme";
import { Account, ACCOUNT_SECTIONS } from "./Account";
import { api, SignedOut, type CloudOrg, type CloudUser, type Me } from "./api";
import { ADMIN_PAGES, isInstancePage, pageFor, pageHref, readRoute, routeHref, runtimeHref, type Page, type Route } from "./route";
import { Usage } from "./Usage";
import { Updates } from "./Updates";
import { Home } from "./Home";
import { People } from "./People";
import { Projects } from "./Projects";
import { Settings } from "./Settings";
import { Agents } from "./Agents";
import { Connections } from "./Connections";
import { TelemetryNotice } from "./Telemetry";
import { SignIn } from "./SignIn";
import { InstanceAlarms, InstanceFleetPage, InstanceOverview, useAlarmCounts } from "./Instance";
import { RuntimePage } from "./RuntimePage";
import { worst } from "./instanceModel";
import { useOpenQuark } from "./runtime";

const NAV: { page: Page; label: string; icon: IconName }[] = [
  { page: "home", label: "Home", icon: "home" },
  { page: "projects", label: "Projects", icon: "repository" },
  { page: "people", label: "People", icon: "people" },
  { page: "agents", label: "Agents", icon: "worker" },
  { page: "connections", label: "Connections", icon: "link" },
  { page: "usage", label: "Usage", icon: "usage" },
  { page: "updates", label: "Updates", icon: "download" },
  { page: "settings", label: "Org settings", icon: "settings" },
];
/** The instance admin's pages: the Quark Cloud Platform scope, every org on this Quark Cloud. */
const INSTANCE_NAV: { page: Page; label: string; icon: IconName }[] = [
  { page: "instance", label: "Overview", icon: "home" },
  { page: "instance-fleet", label: "Fleet", icon: "server" },
  { page: "instance-alarms", label: "Alarms", icon: "bell" },
  { page: "instance-access", label: "Access", icon: "lock" },
];
const TITLE: Record<Page, string> = {
  home: "Home", projects: "Projects", people: "People", agents: "Agents", connections: "Connections", usage: "Usage", updates: "Updates",
  settings: "Org settings", account: "Your account", instance: "Overview", "instance-fleet": "Fleet", "instance-alarms": "Alarms", "instance-access": "Access",
};
const PLATFORM = "Quark Cloud Platform";
const NAV_ITEM = "flex h-[34px] items-center gap-2.5 rounded-m px-2.5 text-dim no-underline hover:bg-selection hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-accent aria-[current=page]:bg-selection-strong aria-[current=page]:font-medium aria-[current=page]:text-fg";

/** A person's role in an org, in one word. Owner stands above admin; roles the console no longer offers read as Member. */
export function roleWord(o: { role: string; owner?: boolean }): string {
  return o.owner ? "Owner" : o.role === "admin" ? "Admin" : "Member";
}

/** Signs this browser out. Quark Cloud clears the session and sends the browser to its sign-in page. */
function signOut() {
  const f = document.createElement("form");
  f.method = "post";
  f.action = "/auth/web/logout";
  document.body.appendChild(f);
  f.submit();
}

const ROW = "flex w-full min-w-0 cursor-pointer items-center gap-2.5 rounded-m border-0 bg-transparent px-2 text-left font-sans text-control text-fg hover:bg-selection focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-accent";

export function Console() {
  const [route, setRoute] = useState(readRoute);
  const [me, setMe] = useState<Me | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [newName, setNewName] = useState("");
  const theme = useThemePreference();

  useEffect(() => {
    const onPop = () => setRoute(readRoute());
    addEventListener("popstate", onPop);
    return () => removeEventListener("popstate", onPop);
  }, []);
  const loadMe = useCallback(() => api.me().then((m) => {
    // No org yet (new, or left or deleted their last): setting one up is on Quark Cloud's own page.
    if (m.orgs.length === 0) location.assign("/");
    else setMe(m);
  }).catch((e) => {
    if (e instanceof SignedOut) location.assign(location.pathname);
    else setErr(e instanceof Error ? e.message : String(e));
  }), []);
  useEffect(() => { void loadMe(); }, [loadMe]);

  const go = useCallback((next: Route) => {
    history.pushState(null, "", routeHref(next));
    setRoute(next);
  }, []);
  const linkTo = (to: Route) => ({
    href: routeHref(to),
    onClick: (e: React.MouseEvent) => {
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
      e.preventDefault();
      go(to);
    },
  });
  const link = (page: Page, org: string | null) => linkTo({ page, org, runtime: null });

  const orgs = me?.orgs ?? [];
  // A link to an org you aren't in says so, rather than quietly showing another org.
  const notIn = !!me && !!route.org && !orgs.some((o) => o.id === route.org);
  const fallback = orgs.find((o) => o.role === "admin") ?? orgs[0];
  const org = notIn ? undefined : orgs.find((o) => o.id === route.org) ?? fallback;
  const admin = org?.role === "admin";
  // A member who follows a link to an admin page lands on Home: there are no greyed pages.
  const deployAdmin = !!me?.deployment_admin;
  const page = org ? pageFor(route.page, admin, deployAdmin) : pageFor(route.page, true, deployAdmin);
  const runtime = page === "usage" || page === "instance-fleet" ? route.runtime : null;
  const instance = isInstancePage(page);
  const alarmCounts = useAlarmCounts(deployAdmin);
  const alarmWorst = worst(alarmCounts);

  // The address bar shows the page's name as it is now: an old link, or a page the role doesn't have, is rewritten.
  useEffect(() => {
    if (!me) return;
    const want = routeHref({ page, org: route.org, runtime });
    // Only the page's name is corrected; what a page adds to its own address (an open drawer) stays.
    if (location.pathname !== want.split("?")[0]) history.replaceState(null, "", want);
  }, [me, page, route.org, runtime]);
  useEffect(() => { document.title = [TITLE[page], instance ? PLATFORM : org?.name, "Quark Cloud"].filter(Boolean).join(" · "); }, [page, instance, org?.name]);

  const orgGroups: MenuGroup[] = [
    { label: "Your orgs", actions: orgs.map((o) => ({
      label: o.name, description: roleWord(o), icon: !instance && o.id === org?.id ? <Icon name="check" size={14} /> : undefined, testid: `org-${o.id}`,
      onSelect: () => go({ page: page === "account" || instance ? "home" : page, org: o.id, runtime: null }),
    })) },
    // Settings that cover every org sit in their own scope, so it is always clear when a change reaches beyond one org.
    ...(deployAdmin ? [{ label: "Instance admin", actions: [{
      label: PLATFORM, description: "Every org on this Quark Cloud", icon: instance ? <Icon name="check" size={14} /> : undefined, testid: "scope-platform",
      onSelect: () => go({ page: "instance", org: org?.id ?? route.org, runtime: null }),
    }] }] : []),
    // The menu hands focus back to its button as it closes; the dialog opens after that, so it can return focus there.
    { actions: [{ label: "Create an org…", icon: <Icon name="plus" size={14} />, testid: "org-create", onSelect: () => { setNewName(""); setTimeout(() => setCreating(true), 0); } }] },
  ];
  const personGroups: MenuGroup[] = [
    { actions: [{ label: "Your account", testid: "person-account", onSelect: () => go({ page: "account", org: org?.id ?? route.org, runtime: null }) }] },
    { label: "Appearance", value: theme, onChange: (v) => setThemePreference(v as ThemePreference),
      options: [{ value: "system", label: "System" }, { value: "light", label: "Light" }, { value: "dark", label: "Dark" }] },
    { actions: [{ label: "Sign out", testid: "person-sign-out", onSelect: signOut }] },
  ];

  if (!me) {
    return (
      <div className="grid h-full place-items-center bg-bg p-6 font-sans text-control text-fg">
        {err ? <div className="w-full max-w-[480px]"><Banner tone="danger" title="Quark Cloud didn't answer." action={<Button onClick={() => { setErr(null); void loadMe(); }}>Try again</Button>}>{err}</Banner></div>
          : <QuarkLoader title="Opening the console" />}
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-[600px] bg-bg font-sans text-control text-fg" data-testid="console">
      <nav className="flex w-[248px] flex-none flex-col gap-0.5 border-r border-line bg-surface-1 px-2.5 py-3" aria-label={org ? org.name : "Quark Cloud"}>
        <a {...(org ? link("home", org.id) : { href: "/console/" })} aria-label="Quark Cloud, Home" data-testid="brand"
          className="flex h-9 flex-none items-center rounded-m px-[9px] no-underline hover:bg-selection focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-accent">
          <ProductMark name="Quark Cloud" />
        </a>
        <div className="mt-1.5 mb-2 h-px flex-none bg-line" />
        <Menu label="Orgs" groups={orgGroups} trigger={
          <button type="button" className={cx(ROW, "mb-2 h-12")} data-testid="org-switcher"
            aria-label={instance ? `${PLATFORM}, instance admin. Switch` : org ? `${org.name}, ${roleWord(org)}. Switch org` : "Choose an org"}>
            {instance ? <ScopeMark /> : <ScopeMark org={org?.name ?? "?"} />}
            <span className="flex min-w-0 flex-1 flex-col">
              <span className="truncate font-semibold" data-testid="org-name">{instance ? PLATFORM : org?.name ?? "Choose an org"}</span>
              {instance ? <span className="truncate text-xs text-dim">Instance admin</span>
                : org && <span className="truncate text-xs text-dim" data-testid="my-role">{roleWord(org)}</span>}
            </span>
            <Icon name="chevron-down" size={12} className="text-dim" />
          </button>} />
        {instance && (
          <>
            <span className="px-2.5 pt-1 pb-1 text-xs font-semibold tracking-[0.04em] text-faint uppercase">Instance admin</span>
            {INSTANCE_NAV.map((n) => (
              <a key={n.page} {...link(n.page, org?.id ?? route.org)} aria-current={page === n.page ? "page" : undefined} data-testid={`nav-${n.page}`} className={NAV_ITEM}>
                <Icon name={n.icon} size={16} />{n.label}
                {n.page === "instance-alarms" && !!alarmCounts?.needs && (
                  <span className="ml-auto rounded-full bg-red/20 px-1.5 text-xs font-semibold text-fg tabular-nums" aria-label={`${alarmCounts.needs} need you`}>{alarmCounts.needs}</span>)}
              </a>
            ))}
          </>
        )}
        {org && page !== "account" && !instance && NAV.filter((n) => admin || !ADMIN_PAGES.includes(n.page)).map((n) => (
          <a key={n.page} {...link(n.page, org.id)} aria-current={page === n.page ? "page" : undefined} data-testid={`nav-${n.page}`}
            className="flex h-[34px] items-center gap-2.5 rounded-m px-2.5 text-dim no-underline hover:bg-selection hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-accent aria-[current=page]:bg-selection-strong aria-[current=page]:font-medium aria-[current=page]:text-fg">
            <Icon name={n.icon} size={16} />{n.label}
          </a>
        ))}
        {page === "account" && (
          <>
            {org && (
              <a {...link("home", org.id)} className="mb-1 flex h-[34px] items-center gap-2.5 rounded-m px-2.5 text-dim no-underline hover:bg-selection hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-accent" data-testid="nav-back">
                <Icon name="chevron-right" size={12} className="rotate-180" />Back to {org.name}
              </a>
            )}
            <span className="px-2.5 pt-1 pb-1 text-xs font-semibold tracking-[0.04em] text-faint uppercase">Your account</span>
            {ACCOUNT_SECTIONS.map((sec) => (
              <a key={sec.id} href={`#${sec.id}`} data-testid={`nav-account-${sec.id}`}
                onClick={(e) => { e.preventDefault(); document.getElementById(sec.id)?.scrollIntoView({ block: "start" }); document.getElementById(sec.id)?.querySelector("h2")?.setAttribute("tabindex", "-1"); (document.getElementById(sec.id)?.querySelector("h2") as HTMLElement | null)?.focus({ preventScroll: true }); }}
                className="flex h-[34px] items-center rounded-m px-2.5 text-dim no-underline hover:bg-selection hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-accent">{sec.label}</a>
            ))}
          </>
        )}
        <div className="mt-auto flex flex-col gap-0.5 border-t border-line pt-2">
          {instance && org && (
            <a {...link("home", org.id)} className={NAV_ITEM} data-testid="nav-back-org">
              <Icon name="chevron-right" size={12} className="rotate-180" /><span className="truncate">Back to {org.name}</span>
            </a>
          )}
          {/* An instance admin sees how the whole Quark Cloud is doing from any org page: the worst open alarm. */}
          {!instance && deployAdmin && page !== "account" && (
            <a {...link("instance", org?.id ?? route.org)} className={NAV_ITEM} data-testid="nav-instance">
              <ScopeMark size={18} /><span className="truncate">Instance admin</span>
              {alarmWorst !== "ok" && alarmCounts && (
                <span className="ml-auto" title={alarmWorst === "needs" ? `${alarmCounts.needs} need you` : alarmWorst === "busy" ? `${alarmCounts.busy} repairing` : `${alarmCounts.warn} watching`}>
                  <StatePill state={alarmWorst} label={String(alarmWorst === "needs" ? alarmCounts.needs : alarmWorst === "busy" ? alarmCounts.busy : alarmCounts.warn)} />
                  <span className="sr-only">{alarmWorst === "needs" ? " need you" : alarmWorst === "busy" ? " repairing" : " watching"}</span>
                </span>)}
            </a>
          )}
          {org && !instance && <OpenQuark org={org} user={me.user} />}
          <Menu label="You" groups={personGroups} trigger={
            <button type="button" className={cx(ROW, "h-12")} aria-label={`${me.user.name}. Your account, appearance and sign out`} data-testid="person-menu">
              <PersonMark name={me.user.name} login={me.user.login} avatarUrl={me.user.avatar_url} />
              <span className="flex min-w-0 flex-1 flex-col">
                <span className="truncate font-medium">{me.user.name}</span>
                {me.user.login && <span className="truncate text-xs text-dim">@{me.user.login}</span>}
              </span>
              <Icon name="more" size={14} className="text-dim" />
            </button>} />
        </div>
      </nav>
      <main className="flex min-w-0 flex-1 flex-col gap-[18px] overflow-auto px-7 py-[22px]">
        {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}
        {notIn && page !== "account" && !instance && (
          <div data-testid="not-in-org">
            <Banner title="You aren't in the org this link is for." action={fallback && <Button onClick={() => go({ page: "home", org: fallback.id, runtime: null })}>Go to {fallback.name}</Button>}>
              Ask one of its admins to invite you.
            </Banner>
          </div>
        )}
        {instance && <ScopeStrip host={location.host} testid="scope-strip" />}
        {org && !instance && <TelemetryNotice key={`notice-${org.id}`} org={org} user={me.user.id} />}
        {org && page === "home" && <Home key={org.id} org={org} user={me.user} link={(p) => link(p, org.id)} runtimeHref={(id) => runtimeHref(id, org.id)} />}
        {org && page === "projects" && <Projects key={org.id} org={org} user={me.user} usageHref={(id) => runtimeHref(id, org.id)} />}
        {org && page === "people" && <People key={org.id} org={org} me={me.user.id} left={() => { go({ page: "home", org: null, runtime: null }); void loadMe(); }} />}
        {org && page === "agents" && <Agents key={org.id} org={org} me={me.user.id} />}
        {org && page === "connections" && <Connections key={org.id} org={org} />}
        {org && page === "updates" && <Updates key={org.id} org={org} user={me.user} />}
        {org && page === "usage" && <Usage key={org.id} org={org} user={me.user} runtime={runtime} show={(id) => go({ page: "usage", org: org.id, runtime: id })} />}
        {org && page === "settings" && <Settings key={org.id} org={org} people={link("people", org.id)}
          changed={(deleted) => { if (deleted) go({ page: "home", org: null, runtime: null }); void loadMe(); }} />}
        {page === "instance" && <InstanceOverview link={(p) => link(p, org?.id ?? route.org)} go={(p) => go({ page: p, org: org?.id ?? route.org, runtime: null })} />}
        {page === "instance-fleet" && (runtime
          ? <RuntimePage key={runtime} id={runtime} fleet={link("instance-fleet", org?.id ?? route.org)} leave={() => go({ page: "instance-fleet", org: org?.id ?? route.org, runtime: null })} />
          : <InstanceFleetPage runtime={(id) => linkTo({ page: "instance-fleet", org: org?.id ?? route.org, runtime: id })} />)}
        {page === "instance-alarms" && <InstanceAlarms />}
        {page === "instance-access" && <SignIn />}
        {page === "account" && <Account user={me.user} orgs={orgs} open={(id) => go({ page: "home", org: id, runtime: null })} changed={() => void loadMe()}
          createOrg={() => { setNewName(""); setCreating(true); }} />}
      </main>
      <Dialog open={creating} onOpenChange={setCreating} form title="Create an org" testid="create-org"
        keep="Cancel" action={newName.trim() ? `Create ${newName.trim()}` : "Create org"} running="Creating…" canAct={newName.trim().length > 0}
        onAction={async () => { const o = await api.createOrg(newName.trim()); await loadMe(); go({ page: "home", org: o.id, runtime: null }); }}>
        <Field label="Org name" hint="Shown to everyone you invite. You can change it later.">
          <TextInput value={newName} maxLength={80} onChange={(e) => setNewName(e.target.value)} />
        </Field>
      </Dialog>
    </div>
  );
}

/** The way from the console into the Quark app, at the foot of the nav. */
function OpenQuark({ org, user }: { org: CloudOrg; user: CloudUser }) {
  const quark = useOpenQuark(org, user);
  return (
    <>
      <button type="button" className={cx(ROW, "h-[34px] px-2.5 text-dim hover:text-fg")} disabled={quark.starting} onClick={() => void quark.open()} data-testid="open-quark">
        {quark.starting ? <Spinner /> : <ProductMark size={16} />}{quark.starting ? "Starting Quark…" : "Open Quark"}
        {!quark.starting && <Icon name="open" size={14} className="ml-auto text-faint" />}
      </button>
      {quark.error && <div className="px-1 pb-1"><Banner tone="danger" title="Quark didn't open.">{quark.error}</Banner></div>}
    </>
  );
}
