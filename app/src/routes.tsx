// What each route renders: one line per screen, keyed by its name in `ROUTES`
// (nav.ts). TypeScript requires an entry for every route. Project screens sit under the
// project header (its tabs); the old Dispatch and Automation links open those Settings groups.
import React, { useEffect, useState, useSyncExternalStore } from "react";
import { go, useRoute, type Route } from "./nav";
import { loadPart } from "./parts";
import { Button } from "./ui";
import { Projects } from "./screens/Projects";
import { NewProject } from "./screens/NewProject";
import { ImportProjects } from "./screens/ImportProjects";
import { Conversation, ProjectBoard } from "./screens/ProjectBoard";
import { Memory } from "./screens/Memory";
import { AllLibraries, Library } from "./screens/Library";
import { Issues } from "./screens/Issues";
import { Decisions } from "./screens/Decisions";
import { Dispatch } from "./screens/Dispatch";
import { WorkerRoute } from "./screens/Agents";
import { DecisionLog, Inbox } from "./screens/Inbox";
import { PullRequests } from "./screens/PullRequests";
import { PullRequestView } from "./screens/PullRequestView";
import { Accounts } from "./screens/Accounts";
import { Connections } from "./screens/Connections";
import { Hosts } from "./screens/Hosts";
import { SettingsPage } from "./screens/settings/SettingsPage";
import { SplitPlan } from "./screens/SplitPlan";
import { TransferPlan } from "./screens/TransferPlan";
import { Metrics } from "./screens/dashboard/Metrics";
import { Overview } from "./screens/dashboard/Overview";
import { Catalogue } from "./screens/Catalogue";
import { Setup } from "./screens/Setup";
import { Updates } from "./screens/Updates";
import { Privacy } from "./screens/Privacy";
import { About } from "./screens/About";
import { NotFound } from "./screens/NotFound";
import { ProjectFrame } from "./shell/ProjectHeader";
import { connectionId, onConnectionChange } from "./api/client";
import { useStore } from "./store";

/** The Audit log loads on demand, through loadPart like every other part. */
function AuditLogRoute() {
  const [part, setPart] = useState<React.ComponentType | null>(null);
  const [error, setError] = useState<Error | null>(null);
  const [again, setAgain] = useState(0);
  useEffect(() => {
    let live = true;
    void loadPart(() => import("./screens/AuditLog"), "AuditLog")
      .then((c) => { if (live) { setPart(() => c); setError(null); } })
      .catch((e) => { if (live) setError(e instanceof Error ? e : new Error("The audit log did not load.")); });
    return () => { live = false; };
  }, [again]);
  if (error) return <><div className="header"><h1>Audit log</h1></div><div className="screen scroll"><div className="flex flex-col gap-3"><p className="form-error" role="alert">{error.message}</p><div><Button onClick={() => setAgain((n) => n + 1)} data-testid="audit-retry-load">Try again</Button></div></div></div></>;
  if (!part) return <><div className="header"><h1>Audit log</h1></div><div className="screen scroll"><p className="faint">Loading the audit log…</p></div></>;
  return <>{React.createElement(part)}</>;
}

type Screens = { [N in Route["name"]]: (r: Extract<Route, { name: N }>) => React.ReactNode };

const framed = (r: Route, project: string, node: React.ReactNode) => <ProjectFrame key={project} route={r} project={project}>{node}</ProjectFrame>;

export const SCREENS: Screens = {
  projects: () => <Projects />,
  new: () => <NewProject onCreated={(id) => go({ name: "project", id })} />,
  import: (r) => <ImportProjects key={r.source ?? ""} source={r.source} />,
  project: (r) => framed(r, r.id, <Conversation key={r.id} id={r.id} />),
  work: (r) => framed(r, r.project, <ProjectBoard key={r.project} id={r.project} />),
  issues: (r) => framed(r, r.project, <Issues key={r.project} project={r.project} id={r.id} />),
  pulls: (r) => framed(r, r.project, r.id ? <PullRequestView key={r.id} id={r.id} project={r.project} /> : <PullRequests key={r.project} project={r.project} />),
  decisions: (r) => framed(r, r.project, <Decisions key={r.project} project={r.project} id={r.id} />),
  memory: (r) => framed(r, r.project, <Memory key={r.project} project={r.project} id={r.id} />),
  library: (r) => framed(r, r.project, <Library key={r.project} project={r.project} slug={r.slug} />),
  artifact: (r) => framed(r, r.project, <Conversation key={r.project} id={r.project} artifact={r.slug} />),
  sidechat: (r) => framed(r, r.project, <Conversation key={r.project} id={r.project} sideChat={r.chat} />),
  dispatch: (r) => framed(r, r.project, <SettingsPage key={r.project} project={r.project} group="dispatch" />),
  overview: (r) => framed(r, r.project, <Overview key={r.project} project={r.project} />),
  settings: (r) => framed(r, r.project, <SettingsPage key={r.project} project={r.project} group={r.group} setting={r.setting} />),
  transfer: (r) => framed(r, r.project, <TransferPlan key={r.project} project={r.project} />),
  split: (r) => framed(r, r.project, <SplitPlan key={r.project} project={r.project} />),
  metrics: (r) => framed(r, r.project, <Metrics key={r.project} project={r.project} />),
  automation: (r) => framed(r, r.project, <SettingsPage key={r.project} project={r.project} group="notifications" />),
  task: (r) => <WorkerRoute key={r.id} id={r.id}>{(pid) => framed(r, pid, <Conversation key={pid} id={pid} worker={r.id} />)}</WorkerRoute>,
  inbox: (r) => <Inbox id={r.id} />,
  decisionlog: () => <DecisionLog />,
  prs: () => <PullRequests />,
  libraries: () => <AllLibraries />,
  pr: (r) => <PullRequestView key={r.id} id={r.id} />,
  accounts: () => <Accounts />,
  defaults: (r) => <Dispatch key="defaults" tab={r.tab} />,
  connections: (r) => <Connections id={r.id} />,
  hosts: () => <Hosts />,
  setup: () => <Setup />,
  updates: (r) => <Updates key={r.action ?? ""} check={r.action === "check"} />,
  privacy: () => <Privacy />,
  about: () => <About />,
  catalogue: () => <Catalogue />,
  auditlog: () => <AuditLogKeyed />,
  notfound: () => <NotFound />,
};

/** Remounts the Audit log when the connection moves or a sign-in here ends
 * or begins again, even without a reload: switching restores the other
 * connection's last route, which may also be #/audit-log, and a new
 * sign-in's rows must not be the former sign-in's. */
function AuditLogKeyed() {
  const conn = useSyncExternalStore(onConnectionChange, connectionId, () => "local");
  const epoch = useStore((s) => s.authEpoch);
  return <AuditLogRoute key={`${conn}#${epoch}`} />;
}

/** Renders the current route's screen. A new sign-in (or a connection move) remounts it, so
 *  each sign-in starts from a fresh screen; a same-sign-in start (a wake, a restore, a retry)
 *  leaves it in place. */
export function RouteView() {
  const route = useRoute();
  const conn = useSyncExternalStore(onConnectionChange, connectionId, () => "local");
  const epoch = useStore((s) => s.signinEpoch);
  const render = SCREENS[route.name] as (r: Route) => React.ReactNode;
  return <React.Fragment key={`${conn}#${epoch}`}>{render(route)}</React.Fragment>;
}
