// What each route renders: one line per screen, keyed by its name in `ROUTES`
// (nav.ts). TypeScript requires an entry for every route. Project screens sit under the
// project header (its tabs); the old Dispatch and Automation links open those Settings groups.
import React from "react";
import { go, useRoute, type Route } from "./nav";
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
  defaults: () => <Dispatch key="defaults" />,
  connections: (r) => <Connections id={r.id} />,
  hosts: () => <Hosts />,
  setup: () => <Setup />,
  updates: (r) => <Updates key={r.action ?? ""} check={r.action === "check"} />,
  privacy: () => <Privacy />,
  about: () => <About />,
  catalogue: () => <Catalogue />,
  notfound: () => <NotFound />,
};

/** Renders the current route's screen. */
export function RouteView() {
  const route = useRoute();
  const render = SCREENS[route.name] as (r: Route) => React.ReactNode;
  return <>{render(route)}</>;
}
