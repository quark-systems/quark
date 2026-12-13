// The console's calls to Quark Cloud's org API. The console is served by Quark Cloud itself, so it
// trades the browser's session cookie for a short token (`POST /v1/auth/web/session`, same origin
// only) and calls the API directly. Types are shared with the Quark app (../cloud.ts).
import type { CloudCluster, CloudOrg, CloudUser, NewInvitation, OrgInvitation, OrgMember, OrgRole } from "../cloud";

export type { CloudCluster, CloudOrg, CloudUser, NewInvitation, OrgInvitation, OrgMember, OrgRole };

/** A worker host as the Quark Cluster reports it. */
export interface WorkerHost { name: string; id?: string; state: string }
/** What the Quark Cluster says about one Cluster right now; `state` null when it didn't answer. */
export interface LiveCluster { state: string | null; worker_hosts: WorkerHost[] | null }
export interface Fleet { reachable: boolean; clusters: Record<string, LiveCluster> }

type Method = "GET" | "POST" | "PATCH" | "DELETE";

/** Signed out (the session lapsed): the console sends the browser to sign in again. */
export class SignedOut extends Error {}

let token: { value: string; until: number } | null = null;

async function session(): Promise<string> {
  if (token && Date.now() < token.until) return token.value;
  const r = await fetch("/v1/auth/web/session", { method: "POST", credentials: "same-origin" });
  if (r.status === 401) throw new SignedOut("Sign in to Quark Cloud again.");
  if (!r.ok) throw new Error(`Quark Cloud answered ${r.status}`);
  const v = (await r.json()) as { access_token: string; expires_in: number };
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
  if (!r.ok) throw new Error(v?.error?.message ?? `Quark Cloud answered ${r.status}`);
  return v as T;
}

const org = (id: string) => `/v1/orgs/${encodeURIComponent(id)}`;

export const api = {
  me: () => call<{ user: CloudUser; orgs: CloudOrg[] }>("GET", "/v1/me"),
  members: (o: string) => call<{ members: OrgMember[] }>("GET", `${org(o)}/members`).then((r) => r.members),
  setRole: (o: string, user: string, role: OrgRole) => call<null>("PATCH", `${org(o)}/members/${encodeURIComponent(user)}`, { role }),
  removeMember: (o: string, user: string) => call<null>("DELETE", `${org(o)}/members/${encodeURIComponent(user)}`),
  invitations: (o: string) => call<{ invitations: OrgInvitation[] }>("GET", `${org(o)}/invitations`).then((r) => r.invitations),
  invite: (o: string, role: OrgRole, login?: string) => call<NewInvitation>("POST", `${org(o)}/invitations`, { role, login: login || null }),
  revokeInvitation: (o: string, id: string) => call<null>("DELETE", `${org(o)}/invitations/${encodeURIComponent(id)}`),
  clusters: (o: string) => call<{ data_planes: CloudCluster[] }>("GET", `${org(o)}/data-planes`).then((r) => r.data_planes),
  fleet: (o: string) => call<Fleet>("GET", `${org(o)}/fleet`),
  createCluster: (o: string, name: string) => call<{ data_plane: CloudCluster }>("POST", `${org(o)}/data-planes`, { name, region: "cluster" }),
  deleteCluster: (o: string, id: string) => call<null>("DELETE", `${org(o)}/data-planes/${encodeURIComponent(id)}`),
};

/** How long Quark Cloud took to answer, for its health tile. */
export async function timed<T>(f: () => Promise<T>): Promise<{ value: T; ms: number }> {
  const t = performance.now();
  const value = await f();
  return { value, ms: Math.round(performance.now() - t) };
}
