// The console's calls to Quark Cloud's org API. The console is served by Quark Cloud itself, so it
// trades the browser's session cookie for a short token (`POST /v1/auth/web/session`, same origin
// only) and calls the API directly. Types are shared with the Quark app (../cloud.ts).
import type { CloudCluster, CloudOrg, CloudRelease, CloudUser, NewInvitation, OrgInvitation, OrgMember, OrgRole } from "../cloud";
import { reloadAndHang, webSessionChanged } from "../webSession";

export type { CloudCluster, CloudOrg, CloudRelease, CloudUser, NewInvitation, OrgInvitation, OrgMember, OrgRole };

/** A worker host as the Quark Cluster reports it. */
export interface WorkerHost { name: string; id?: string; state: string; node?: string | null }
/** What the Quark Cluster says about one Cluster right now; `state` null when it didn't answer. */
/** What the Quark Cluster says now. `current`: on the newest image (null when it can't tell). */
/** `idle_minutes`: how long no agent has been working (null when asleep). */
export interface LiveCluster {
  state: string | null; current?: boolean | null; wake_error?: string | null; worker_hosts: WorkerHost[] | null;
  wake_error_since?: string | null; idle_minutes?: number | null; size?: { memory_bytes?: number | null; storage_bytes?: number | null } | null;
}
/** A Quark project of the org, as its runtime last reported it. */
/** What a project is doing, as its runtime last reported it: idle once it has said nothing for three minutes. */
export type ProjectActivity = "working" | "needs_you" | "idle";
/** `kept_until`: its owner was removed from the org; it is kept, stopped, until then. */
export interface OrgProject {
  id: string; name: string; status: string; repos: number; updated_at: string; runtime: string; owner: CloudUser | null;
  created_at?: string | null; activity?: ProjectActivity | null; last_active?: string | null; agents?: string[]; repositories?: string[]; kept_until?: string | null;
}
/** The id of a project's owner: Quark Cloud names them as a person, and before the redesign by id alone. */
export function ownerId(p: { owner: unknown }): string | null {
  const o = p.owner as { id?: string } | string | null | undefined;
  return typeof o === "string" ? o : o?.id ?? null;
}
/** How far an org's first-time setup has got, for its admins. */
export interface OrgSetupState { github_connected: boolean; agents_chosen: boolean; invited: boolean; invite_skipped: boolean; projects: number }
/** An org in brief: its admins for everyone, and counts for admins. */
export interface OrgSummary { admins: CloudUser[]; people?: number; invited?: number; connected_people?: number; projects?: number }
/** A one-time agreement an org admin accepted for every runtime in the org, such as IBM Bob's license. */
export interface AgentConsent { harness: string; consent: string; by: string; by_name: string; at: string }
/** How an org's runtimes move to a new Quark Cloud release (crates/quark-control/src/updates.rs): by hand, while
 * each sleeps, or in a weekly window (`day` 0 = Sunday and `hour`, both UTC, lasting `window_hours`). */
export type UpdateMode = "manual" | "asleep" | "weekly";
export interface UpdatePolicy {
  mode: UpdateMode; day: number; hour: number; window_hours: number;
  /** False when this Quark Cloud runs no runtimes on a Quark Cluster: nothing to upgrade. */
  available: boolean; set_by: string | null; set_at: string | null;
}

/** An org's telemetry policy and your own level in it (docs/configuration/telemetry.md). */
export type TelemetryLevelName = "off" | "usage" | "content";
export interface OrgTelemetry {
  /** False when this Quark Cloud collects no telemetry (deployed without a PostHog key): show none of it. */
  enabled: boolean;
  /** The PostHog key and host Quark Cloud was deployed with, for the console's own analytics. */
  key?: string | null;
  host?: string | null;
  /** `default`: what members start at; `floor`: the least anyone may choose (agreeing to it is required); `max`: the most. */
  policy: { default: TelemetryLevelName; floor: TelemetryLevelName; max: TelemetryLevelName; set_by: string | null; set_at: string | null };
  /** `chosen`: your own pick (null: the org's default); `level`: what your projects send at. */
  me: { chosen: TelemetryLevelName | null; level: TelemetryLevelName; agreed: TelemetryLevelName | null; agreed_at: string | null; notice_due: boolean; agreement_required: boolean };
}
/** The instance admin's view of the whole Quark Cloud (crates/quark-control/src/instance.rs). Names, states and use only. */
export type InstanceAlarmState = "needs" | "busy" | "warn" | "done";
export interface InstanceAlarm {
  id: string; state: InstanceAlarmState; title: string; place: string; note: string;
  /** "owner": the runtime's owner was told first. */
  told?: string | null; org?: string | null; runtime?: string | null; node?: string | null;
  since?: string | null; escalates_at?: string | null; cleared_at?: string | null; snoozed_until?: string | null; link?: string | null;
}
export interface AlarmCounts { needs: number; busy: number; warn: number; done: number }
export interface Use { used: number | null; total: number | null; percent: number | null }
export interface InstanceNode {
  name: string; instance_type?: string | null; zone?: string | null; pool?: string | null; ready: boolean | null; created?: number | null;
  memory: Use; cpu: Use; disk: Use;
  /** Memory by org on this node; `org` "other" for what no org owns. */
  by_org: { org: string; memory_bytes: number; percent: number | null }[];
  system_bytes: number | null; system_percent: number | null; runtimes: string[];
  /** Runtimes can wake here at all; whether they do now; and who stopped it since when. Absent: a Quark Cluster too old to say. */
  takes_runtimes?: boolean; taking_wakes?: boolean; held?: { since: string; by: string } | null;
}
export interface InstanceRuntime {
  id: string; status: string; delete_attempts: number; last_delete_attempt_at: string | null; state: string | null; owner: CloudUser | null; version: string | null; last_seen: string | null;
  wake_error: string | null; wake_error_since: string | null; memory_bytes: number | null; nodes: string[];
  worker_hosts: WorkerHost[] | null;
  /** Workers at work, as it last reported; null while it sleeps or when it is too old to say. */
  workers_running?: number | null;
  projects: { id: string; name: string; activity: string | null; last_active: string | null }[];
}
export interface InstanceOrg { id: string; name: string; slug: string; people: number; created_at: string; memory_bytes: number; runtimes: InstanceRuntime[] }
export interface InstanceFleet {
  host: string; at: string;
  /** `set_up` false: the Quark Cluster has no Prometheus; a note, never an alarm. */
  metrics: { ok: boolean; problem: string | null; problems: string[]; set_up?: boolean };
  cluster_reachable: boolean;
  totals: {
    orgs: number; people: number; runtimes: number; runtimes_awake: number; projects: number;
    worker_hosts: number; worker_hosts_awake: number; nodes: number; nodes_ready: number;
    memory: Use | null; cpu: Use | null; disk: Use | null;
    workers: Record<string, number> | null; unschedulable: number | null;
  };
  orgs: InstanceOrg[]; nodes: InstanceNode[];
  alarms: InstanceAlarm[]; repaired: InstanceAlarm[]; alarm_counts: AlarmCounts;
  thresholds: { warn: number; crit: number };
}
/** A worker host on a runtime's map: `state` and `node` from the Quark Cluster, the rest as the runtime last said. */
export interface MapHost {
  name: string; id: string | null; state: string | null; node: string | null;
  health: "healthy" | "degraded" | "unreachable" | "asleep" | null; reason: string | null; since: string | null;
  sample: { at: string; cpu: number; memory_used_bytes: number; memory_total_bytes: number; disk_free_bytes: number } | null;
}
/** `host`: a worker host's id; null on the runtime itself, or waiting for a place. */
export interface MapWorker {
  id: string; project: string; title: string; harness: string | null; state: string; host: string | null; parked: boolean; memory_bytes: number | null; since: string | null;
}
/** One runtime with its worker hosts and workers (crates/quark-control/src/runtime_map.rs). */
/** GiB a runtime is given; `default_gib` when nobody changed it. */
export interface RuntimeMemory { gib: number; default_gib: number; max_gib: number }
export interface RuntimeMap {
  id: string; status: string; state: string | null; node: string | null; owner: CloudUser | null; org: { id: string; name: string } | null;
  version: string | null; last_seen: string | null; wake_error: string | null;
  /** Absent or null: this Quark Cluster can't change it for one runtime, or didn't say. */
  memory?: RuntimeMemory | null;
  core: { cpu: number; memory_used_bytes: number; memory_total_bytes: number } | null;
  projects: { id: string; name: string; activity: string | null; last_active: string | null; agents?: string[] }[];
  worker_hosts: MapHost[]; workers: MapWorker[]; workers_total: number; workers_running: number;
  /** Null: it never reported its workers. */
  reported_at: string | null; at: string;
}
export type HistoryWindow = "1h" | "24h" | "7d";
/** Percent over time: `series.cpu|memory|disk`, a point every `step` seconds from `start`. */
export interface InstanceHistory { start: number; step: number; series: Record<string, (number | null)[]> }
/** `capacity`: how many runtimes the cluster holds awake at once, and how many are. */
export interface Fleet { reachable: boolean; clusters: Record<string, LiveCluster>; capacity?: { max_awake: number; awake: number } | null }
/** How long each Cluster's core was awake this month (UTC), measured from its heartbeats. Absent: not awake at all. */
export interface Usage {
  month?: string; from: string; to: string;
  clusters: Record<string, { awake_hours: number; days: { day: string; hours: number }[]; storage_bytes?: number | null; last_awake?: string | null }>;
  /** Last month's awake hours up to the same day and hour. */
  previous_awake_hours_to_date?: number | null;
}
/** `manage_url`: GitHub's page for choosing the repositories the App may reach. The detail is only on the org's linked installation. */
export interface GitHubInstallation {
  id: number; account: string; kind?: string; account_kind?: string | null;
  repositories?: number | null; installed_by?: CloudUser | null; installed_at?: string | null; manage_url?: string | null;
}
export interface OrgGitHub { ready: boolean; install_url?: string; installation: GitHubInstallation | null; linkable: GitHubInstallation[] }
export type TrackerKind = "jira" | "linear";
/** The org's choice for one issue tracker. `people` (admins): who connected their own account. */
export interface OrgTracker {
  kind: TrackerKind; on: boolean; site?: string | null; workspace?: string | null;
  connected?: number; members?: number; projects?: number | null; since?: string | null;
  people?: { user: CloudUser; connected_at?: string | null }[];
}
/** One of the person's own tracker sign-ins: never the token. `orgs`: where their orgs use it. */
export interface MyTracker { kind: TrackerKind; hint?: string; email?: string | null; since?: string | null; orgs?: { org: string; site?: string | null; workspace?: string | null }[] }
/** Whether the org allows an agent, and how its people may sign in to it. No entry: allowed, either way. */
export interface AgentPolicy {
  harness: string; allowed: boolean; subscription: boolean; api_key: boolean;
  /** How many people in the org have connected it. */
  connected?: number;
  /** For admins: each person in the org, and how they connected it (null: not connected). */
  people?: AgentPerson[];
}
export interface AgentPerson { user: CloudUser; method: "subscription" | "api_key" | null; connected_at?: string | null }
/** An agent's license, to read before accepting it for the org. */
export interface AgentLicense { title: string; text: string }

/**
 * Policies with each agent's connections folded in. Where Quark Cloud reports connections at all, an agent
 * without a key has none; an agent the org set no policy for gets the default one (allowed, either way).
 */
export function withConnections(policies: AgentPolicy[], connections: Record<string, { connected: number; people?: AgentPerson[] }> | undefined): AgentPolicy[] {
  if (!connections) return policies;
  const out = policies.map((p) => ({ ...p, connected: connections[p.harness]?.connected ?? 0, people: connections[p.harness]?.people }));
  for (const [harness, c] of Object.entries(connections)) {
    if (!out.some((p) => p.harness === harness)) out.push({ harness, allowed: true, subscription: true, api_key: true, connected: c.connected, people: c.people });
  }
  return out;
}

type Method = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

/** Quark Cloud refused a request: its message, the HTTP status, its `error.code` ("token_refused", "last_owner") and anything else it said. */
export class ApiError extends Error {
  constructor(message: string, public status: number, public code: string | null, public more: Record<string, unknown> = {}) { super(message); }
}

/** Signed out (the session lapsed): the console sends the browser to sign in again. */
export class SignedOut extends Error {}

let token: { value: string; until: number } | null = null;
let thisSession: string | null = null;

/** The sign-in this browser is (a session's `id`), once the console has a token. */
export function currentSession(): string | null {
  return thisSession;
}

async function session(): Promise<string> {
  if (token && Date.now() < token.until) return token.value;
  const r = await fetch("/v1/auth/web/session", { method: "POST", credentials: "same-origin" });
  if (r.status === 401) throw new SignedOut("Sign in to Quark Cloud again.");
  if (!r.ok) throw new Error(`Quark Cloud answered ${r.status}`);
  const v = (await r.json()) as { access_token: string; expires_in: number; session?: string | null };
  // A different sign-in than the one this page loaded under (another person signed in
  // in another tab): reload, and never settle, so the reload wins over any handler.
  if (webSessionChanged(thisSession, v.session ?? null)) return reloadAndHang();
  thisSession = v.session ?? null;
  // Renew a minute early, so a call never leaves with a token about to lapse.
  token = { value: v.access_token, until: Date.now() + Math.max(0, v.expires_in - 60) * 1000 };
  return v.access_token;
}

async function call<T>(method: Method, path: string, body?: unknown): Promise<T> {
  const send = async (t: string) => fetch(path, {
    method,
    credentials: "same-origin",
    headers: { Authorization: `Bearer ${t}`, ...(body === undefined ? {} : { "Content-Type": "application/json" }) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  let r = await send(await session());
  if (r.status === 401) {
    token = null;
    r = await send(await session());
  }
  if (r.status === 204) return null as T;
  const text = await r.text();
  const v = text ? JSON.parse(text) : null;
  if (!r.ok) throw new ApiError(v?.error?.message ?? `Quark Cloud answered ${r.status}`, r.status, v?.error?.code ?? null, v?.error ?? {});
  return v as T;
}

const org = (id: string) => `/v1/orgs/${encodeURIComponent(id)}`;

/** A way the person signs in. */
export interface Identity { provider: string; login: string | null; since: string }
/** One place the person is signed in. */
export interface SignedIn { id: string; device: string; since: string; last: string }
/** One of the person's own agent sign-ins, kept at the Quark Cluster's edge: never the key. */
/** `state` "broken": the vendor last refused it, so it has to be connected again. `projects`: how many of the person's projects use it. */
/** `quota`: the latest reading a runtime of theirs took (quarkd's AccountQuota); absent until one reports. */
/** OpenAI's sign-in for Codex under way: the person enters `user_code` at `verification_uri`. */
export interface ChatGptCode { device_auth_id: string; user_code: string; verification_uri: string; interval: number }
export interface ChatGptFinish { state: "pending" | "done"; email?: string | null; plan?: string | null }
/** A Builder ID sign-in for Kiro under way: `pending` goes back to finish it. */
export interface KiroCode { user_code: string; verification_uri: string; interval: number; pending: string }
export interface KiroFinish { state: "pending" | "done" }
export interface MyAgent { kind: string; hint: string; since: string | null; method?: "subscription" | "api_key" | null; plan?: string | null; state?: "ok" | "broken" | null; projects?: number | null; quota?: SignInQuota | null }
export interface SignInQuota { state: string; remaining_percent?: number | null; detail?: string | null; checked_at?: string | null }

/** What an admin needs to make the role Quark assumes in their AWS account. */
/** `own_account`: org admins may also add a role in the AWS account Quark Cloud runs in, under `role_path` with
 *  `role_tag`; Quark adds its guard to every such session. Absent unless the deployment allows it. */
export interface AwsSetup {
  principal: string; external_id: string; trust_policy: unknown; create_role_url?: string;
  own_account?: { account: string; role_path: string; role_tag: Record<string, string> } | null;
}
/** A cloud account agents can work in. Quark assumes a role there, so no key is ever stored. */
/** `may_use`: the person asking may pick it for a project. `people`: who may, by user id; admins only. */
export interface CloudAccount {
  id: string; provider: "aws"; name: string; account: string; role_arn: string; everyone: boolean;
  state: "working" | "refused"; checked_at?: string | null; may_use?: boolean; people?: string[];
  /** Roles agents may pass to CloudFormation and EC2 with it, as ARNs: only in Quark Cloud's own account. */
  pass_roles?: string[];
}
export interface MyCloudAccount { org: string; org_name: string; id: string; name: string; account: string; provider: string; state: "working" | "refused" }

/** Who may sign in to this Quark Cloud. `open`: any GitHub account. `allowlist`: the deployment admins
 *  (numeric GitHub ids, set in the deployment's config), the people on the list, and pending invitees. */
export type SignInMode = "open" | "allowlist";
/** `via`: "admin" when a deployment admin added them, "invitation" when an org invitation let them in. */
export interface AllowedPerson { github_id: string; login: string | null; via: "admin" | "invitation"; added_by: string | null; added_at: string }
export interface SignInRule { mode: SignInMode; admins: string[]; people: AllowedPerson[] }
/** `deployment_admin`: may manage who signs in (the console's Sign-in page). */
export interface Me { user: CloudUser; orgs: CloudOrg[]; deployment_admin?: boolean; sign_in?: SignInMode }

/**
 * One of the person's custom secrets: a key a tool reads from an environment variable. Quark Cloud keeps
 * the rules and the last 4 characters (`hint`), never the value: the Quark Cluster's edge keeps that sealed.
 * `mode` "edge": workers get a stand-in and the edge puts the value in `header` (after `prefix`) on requests
 * to `hosts`. "value": workers get the real value in their environment (weaker; the org may not allow it).
 * `projects`: the project ids whose workers get it; null for all of the person's projects.
 */
/** What the person may keep, from the orgs they are in: the strictest of each. */
/** An org's rules for its members' custom secrets (admins). `hosts` null: any host. */
export interface SecretPolicy {
  allowed: boolean; value_mode: boolean; hosts: string[] | null; blocked: string[];
  /** How many projects keep secrets, how many secrets, and how many use the real value. */
  projects?: number; secrets?: number; value_secrets?: number;
}

export const api = {
  me: () => call<Me>("GET", "/v1/me"),
  /** Quark Cloud's releases, newest first, and the one running. */
  updatePolicy: (o: string) => call<UpdatePolicy>("GET", `${org(o)}/updates`),
  setUpdatePolicy: (o: string, p: { mode: UpdateMode; day?: number; hour?: number }) => call<UpdatePolicy>("PUT", `${org(o)}/updates`, p),
  releases: (limit = 30) => call<{ current: CloudRelease | null; releases: CloudRelease[] }>("GET", `/v1/releases?limit=${limit}`),
  signIn: () => call<SignInRule>("GET", "/v1/sign-in"),
  instanceFleet: () => call<InstanceFleet>("GET", "/v1/instance/fleet"),
  instanceRuntime: (id: string) => call<RuntimeMap>("GET", `/v1/instance/runtimes/${encodeURIComponent(id)}`),
  /** Gives a runtime more memory, or the default again (null). One that is up restarts. */
  setRuntimeMemory: (id: string, gib: number | null) => call<null>("PUT", `/v1/instance/runtimes/${encodeURIComponent(id)}/memory`, { gib }),
  /** Stops new wakes on a node, or allows them again. */
  holdNode: (node: string, hold: boolean) => call<null>(hold ? "PUT" : "DELETE", `/v1/instance/nodes/${encodeURIComponent(node)}/hold`),
  instanceAlarms: () => call<{ alarms: InstanceAlarm[]; repaired: InstanceAlarm[]; alarm_counts: AlarmCounts }>("GET", "/v1/instance/alarms"),
  instanceHistory: (node: string | null, window: HistoryWindow) =>
    call<InstanceHistory>("GET", `/v1/instance/history?window=${window}${node ? `&node=${encodeURIComponent(node)}` : ""}`),
  snoozeAlarm: (id: string, hours: number | null) =>
    call<null>(hours ? "PUT" : "DELETE", `/v1/instance/alarms/${encodeURIComponent(id)}/snooze`, hours ? { hours } : undefined),
  allowSignIn: (login: string) => call<{ github_id: string; login: string }>("POST", "/v1/sign-in/people", { login }),
  setSignInRule: (mode: SignInMode) => call<{ mode: SignInMode }>("PUT", "/v1/sign-in/rule", { mode }),
  disallowSignIn: (githubId: string) => call<null>("DELETE", `/v1/sign-in/people/${encodeURIComponent(githubId)}`),
  identities: () => call<{ identities: Identity[] }>("GET", "/v1/me/identities").then((r) => r.identities),
  sessions: () => call<{ sessions: SignedIn[] }>("GET", "/v1/me/sessions").then((r) => r.sessions),
  endSession: (id: string) => call<null>("DELETE", `/v1/me/sessions/${encodeURIComponent(id)}`),
  trackers: (o: string) => call<{ trackers: OrgTracker[] }>("GET", `${org(o)}/trackers`).then((r) => r.trackers),
  /** Turns a tracker on for the org, or moves it: Quark Cloud checks the Jira site exists first. */
  setTracker: (o: string, kind: TrackerKind, place: string) => call<OrgTracker>("PUT", `${org(o)}/trackers/${kind}`, kind === "jira" ? { site: place } : { workspace: place }),
  removeTracker: (o: string, kind: TrackerKind) => call<null>("DELETE", `${org(o)}/trackers/${kind}`),
  myTrackers: () => call<{ trackers: MyTracker[]; available: TrackerKind[]; ready: boolean }>("GET", "/v1/me/trackers"),
  /** Checked with the tracker before it is kept: `refused`, `check_failed` or `tracker_off` when not. */
  setMyTracker: (kind: TrackerKind, body: { email?: string; token: string }) => call<null>("PUT", `/v1/me/trackers/${kind}`, body),
  removeMyTracker: (kind: TrackerKind) => call<null>("DELETE", `/v1/me/trackers/${kind}`),
  /** 409 `not_configured` when this Quark Cloud has no AWS identity of its own: then no account can be added. */
  awsSetup: (o: string) => call<AwsSetup>("GET", `${org(o)}/aws/setup`),
  cloudAccounts: (o: string) => call<{ accounts: CloudAccount[]; coming: string[]; ready: boolean }>("GET", `${org(o)}/cloud-accounts`),
  /** Tries to assume a role before it is saved. */
  checkRole: (o: string, role_arn: string) => call<{ state: "working" | "refused" }>("POST", `${org(o)}/cloud-accounts/check`, { role_arn }),
  addCloudAccount: (o: string, body: { name: string; account: string; role_arn: string; everyone: boolean; people?: string[] }) => call<CloudAccount>("POST", `${org(o)}/cloud-accounts`, body),
  updateCloudAccount: (o: string, id: string, body: { name?: string; everyone?: boolean; people?: string[]; pass_roles?: string[] }) => call<CloudAccount>("PATCH", `${org(o)}/cloud-accounts/${encodeURIComponent(id)}`, body),
  removeCloudAccount: (o: string, id: string) => call<null>("DELETE", `${org(o)}/cloud-accounts/${encodeURIComponent(id)}`),
  /** Assumes the role again and answers the account as it now stands. */
  checkCloudAccount: (o: string, id: string) => call<CloudAccount>("POST", `${org(o)}/cloud-accounts/${encodeURIComponent(id)}/check`),
  myCloudAccounts: () => call<{ accounts: MyCloudAccount[] }>("GET", "/v1/me/cloud-accounts").then((r) => r.accounts),
  secretPolicy: (o: string) => call<SecretPolicy>("GET", `${org(o)}/secret-policy`),
  setSecretPolicy: (o: string, p: Omit<SecretPolicy, "projects" | "secrets" | "value_secrets">) => call<SecretPolicy>("PUT", `${org(o)}/secret-policy`, p),
  myAgents: () => call<{ agents: MyAgent[]; ready: boolean }>("GET", "/v1/me/agents"),
  setMyAgent: (kind: string, key: string, method?: "subscription" | "api_key") =>
    call<null>("PUT", `/v1/me/agents/${encodeURIComponent(kind)}`, method ? { key, method } : { key }),
  removeMyAgent: (kind: string) => call<null>("DELETE", `/v1/me/agents/${encodeURIComponent(kind)}`),
  startChatGpt: () => call<ChatGptCode>("POST", "/v1/me/agents/codex/chatgpt"),
  finishChatGpt: (c: ChatGptCode) => call<ChatGptFinish>("POST", "/v1/me/agents/codex/chatgpt/finish", { device_auth_id: c.device_auth_id, user_code: c.user_code }),
  startKiroSso: () => call<KiroCode>("POST", "/v1/me/agents/kiro/sso"),
  finishKiroSso: (c: KiroCode) => call<KiroFinish>("POST", "/v1/me/agents/kiro/sso/finish", { pending: c.pending }),
  members: (o: string) => call<{ members: OrgMember[] }>("GET", `${org(o)}/members`).then((r) => r.members),
  setRole: (o: string, user: string, role: OrgRole) => call<null>("PATCH", `${org(o)}/members/${encodeURIComponent(user)}`, { role }),
  setOwner: (o: string, user: string, owner: boolean) => call<null>("PUT", `${org(o)}/members/${encodeURIComponent(user)}/owner`, { owner }),
  createOrg: (name: string) => call<CloudOrg>("POST", "/v1/orgs", { name }),
  updateOrg: (o: string, change: { name?: string; slug?: string }) => call<null>("PATCH", org(o), change),
  /** Deletes the org with its runtimes and their projects. Owners; the name has to match. */
  deleteOrg: (o: string, name: string) => call<null>("DELETE", org(o), { confirm_name: name }),
  removeMember: (o: string, user: string) => call<null>("DELETE", `${org(o)}/members/${encodeURIComponent(user)}`),
  invitations: (o: string) => call<{ invitations: OrgInvitation[] }>("GET", `${org(o)}/invitations`).then((r) => r.invitations),
  /** One link for each GitHub username and email, or one link anyone can use when both are empty. */
  invite: async (o: string, role: OrgRole, logins: string[] = [], emails: string[] = []): Promise<NewInvitation[]> => {
    if (logins.length + emails.length === 0) return [await call<NewInvitation>("POST", `${org(o)}/invitations`, { role })];
    return (await call<{ invitations: NewInvitation[] }>("POST", `${org(o)}/invitations`, { role, logins, emails })).invitations;
  },
  /** A new link for an invitation, since a link can't be read back. The old one stops working. */
  renewInvitation: (o: string, id: string) => call<NewInvitation>("POST", `${org(o)}/invitations/${encodeURIComponent(id)}/link`),
  revokeInvitation: (o: string, id: string) => call<null>("DELETE", `${org(o)}/invitations/${encodeURIComponent(id)}`),
  setup: (o: string) => call<OrgSetupState>("GET", `${org(o)}/setup`),
  markSetup: (o: string, step: "agents_chosen" | "invite_skipped") => call<null>("PUT", `${org(o)}/setup/${step}`),
  summary: (o: string) => call<OrgSummary>("GET", `${org(o)}/summary`),
  projects: (o: string) => call<{ projects: OrgProject[] }>("GET", `${org(o)}/projects`).then((r) => r.projects),
  clusters: (o: string) => call<{ data_planes: CloudCluster[] }>("GET", `${org(o)}/data-planes`).then((r) => r.data_planes),
  fleet: (o: string) => call<Fleet>("GET", `${org(o)}/fleet`),
  usage: (o: string) => call<Usage>("GET", `${org(o)}/usage`),
  createCluster: (o: string, name: string) => call<{ data_plane: CloudCluster }>("POST", `${org(o)}/data-planes`, { name, region: "cluster" }),
  github: (o: string) => call<OrgGitHub>("GET", `${org(o)}/github`),
  linkGitHub: (o: string, installation_id: number) => call<unknown>("PUT", `${org(o)}/github`, { installation_id }),
  unlinkGitHub: (o: string) => call<null>("DELETE", `${org(o)}/github`),
  /** The org's choices, each with who connected the agent (`connections`, keyed by harness; an agent nobody connected has no key). */
  agentPolicies: (o: string) => call<{ policies: AgentPolicy[]; connections?: Record<string, { connected: number; people?: AgentPerson[] }> }>("GET", `${org(o)}/agent-policies`)
    .then((r) => withConnections(r.policies, r.connections)),
  agentConsents: (o: string) => call<{ consents: AgentConsent[] }>("GET", `${org(o)}/agent-consents`).then((r) => r.consents),
  giveAgentConsent: (o: string, harness: string, consent: string) =>
    call<{ consents: AgentConsent[] }>("PUT", `${org(o)}/agent-consents/${encodeURIComponent(harness)}/${encodeURIComponent(consent)}`).then((r) => r.consents),
  /** A harness's one-time agreement with its text, as the installed harness in a runtime of yours ships it. */
  // A sleeping runtime is woken, and asked again every few seconds for up to two minutes while it starts.
  runtimeConsent: async (runtime: string, harness: string, consent: string): Promise<{ title: string; text: string | null }> => {
    const url = `/dp/${encodeURIComponent(runtime)}/v1/harnesses/${encodeURIComponent(harness)}/consents/${encodeURIComponent(consent)}`;
    for (let tries = 0; ; tries++) {
      const r = await fetch(url, { headers: { "X-Quark-Wake": "1", Accept: "application/json" }, credentials: "same-origin" });
      if (r.ok) {
        const v = await r.json() as { title: string; text?: string | null };
        return { title: v.title, text: v.text ?? null };
      }
      if (r.status < 502 || r.status > 504 || tries >= 24) throw new Error(r.status >= 502 ? "Your runtime didn't wake in time. Try again." : `Your runtime answered ${r.status}.`);
      await new Promise((ok) => setTimeout(ok, 5000));
    }
  },
  telemetry: (o: string) => call<OrgTelemetry>("GET", `${org(o)}/telemetry`),
  setTelemetryPolicy: (o: string, p: { default: TelemetryLevelName; floor: TelemetryLevelName; max: TelemetryLevelName }) =>
    call<OrgTelemetry>("PUT", `${org(o)}/telemetry`, p),
  /** null goes back to the org's default. */
  setMyTelemetry: (o: string, level: TelemetryLevelName | null) => call<OrgTelemetry>("PUT", `${org(o)}/telemetry/me`, { level }),
  agreeTelemetry: (o: string) => call<OrgTelemetry>("POST", `${org(o)}/telemetry/agree`),
  setAgentPolicy: (o: string, p: AgentPolicy) =>
    call<AgentPolicy>("PUT", `${org(o)}/agent-policies/${encodeURIComponent(p.harness)}`, { allowed: p.allowed, subscription: p.subscription, api_key: p.api_key }),
  /**
   * Deletes a project of the person's own. Only its runtime can, so this wakes it and asks again while it starts.
   * "archived": Quark kept it instead (it was still being set up, had work that hadn't landed, or an agent wouldn't stop).
   */
  deleteProject: async (runtime: string, project: string, name: string): Promise<"deleted" | "archived"> => {
    const url = `/dp/${encodeURIComponent(runtime)}/v1/projects/${encodeURIComponent(project)}`;
    for (let tries = 0; ; tries++) {
      const r = await fetch(url, { method: "DELETE", credentials: "same-origin", headers: { "X-Quark-Wake": "1", Accept: "application/json", "Content-Type": "application/json" }, body: JSON.stringify({ confirm_name: name }) });
      if (r.status === 204) return "deleted";
      const v = await r.json().catch(() => null) as { error?: { message?: string; code?: string } } | null;
      // A 502 with an error body is the runtime's own answer (an agent couldn't be stopped); without one, it is still waking.
      if (r.status === 409 || (r.status === 502 && v?.error)) return "archived";
      if (r.status >= 502 && r.status <= 504 && tries < 24) { await new Promise((ok) => setTimeout(ok, 5000)); continue; }
      throw new Error(v?.error?.message ?? (r.status >= 502 ? "Your projects didn't wake in time. Try again." : `Quark answered ${r.status}.`));
    }
  },
  /** Asks the cluster to wake a runtime again. Refused with `no_room` while the cluster holds as many awake as it can. */
  retryCluster: (o: string, id: string) => call<null>("POST", `${org(o)}/data-planes/${encodeURIComponent(id)}/retry`),
  wakeCluster: (o: string, id: string) => call<null>("POST", `${org(o)}/data-planes/${encodeURIComponent(id)}/wake`),
  suspendCluster: (o: string, id: string) => call<null>("POST", `${org(o)}/data-planes/${encodeURIComponent(id)}/suspend`),
  upgradeCluster: (o: string, id: string) => call<null>("POST", `${org(o)}/data-planes/${encodeURIComponent(id)}/upgrade`),
  deleteCluster: (o: string, id: string) => call<null>("DELETE", `${org(o)}/data-planes/${encodeURIComponent(id)}`),
  /** Quark Cloud administrators only: forget a `deleting` runtime anyway. The id has to be typed back. */
  removeClusterAnyway: (o: string, id: string, confirmId: string) =>
    call<null>("POST", `${org(o)}/data-planes/${encodeURIComponent(id)}/remove`, { confirm_id: confirmId }),
};

/** How long Quark Cloud took to answer, for its health tile. */
export async function timed<T>(f: () => Promise<T>): Promise<{ value: T; ms: number }> {
  const t = performance.now();
  const value = await f();
  return { value, ms: Math.round(performance.now() - t) };
}
