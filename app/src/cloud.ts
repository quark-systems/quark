// Quark Cloud's org API for the console: orgs, people, invitations and Clusters. It works
// in both clients. The desktop app calls through its shell, which holds the sign-in
// (src-tauri/src/remote.rs, `remote_cloud`). A browser showing a Quark Cluster at
// `/dp/<id>/` is on Quark Cloud's own origin: it trades its session cookie for a short
// token (`POST /v1/auth/web/session`) and calls the API directly.
import { isHostedPage, remoteConnection, SigninMovedError } from "./api/client";
import { remoteAvailable } from "./remote";
import type { ChatGptCode, ChatGptFinish, KiroCode, KiroFinish, MyAgent } from "./console/api";
import { noteWebSession, reloadAndHang, startFreshForUnknownWebSession } from "./webSession";

export type OrgRole = "viewer" | "member" | "admin";
/** `avatar_url`: their GitHub picture, from sign-in. */
export interface CloudUser { id: string; name: string; login?: string | null; avatar_url?: string | null }
export interface CloudOrg { id: string; name: string; role: OrgRole; slug?: string; owner?: boolean }
/** `agents`, `projects`, `last_active`: for admins on every row, for others on their own row only. */
export interface OrgMember { user: CloudUser; role: OrgRole; owner?: boolean; agents?: string[]; projects?: number; last_active?: string | null }
/** `email` only labels the link: Quark Cloud sends no mail. Expired invitations stay listed for 30 days. */
export interface OrgInvitation { id: string; role: OrgRole; login?: string | null; email?: string | null; state?: "invited" | "expired"; invited_by: CloudUser; expires_at: string }
export interface NewInvitation { id: string; code: string; role: OrgRole; login?: string | null; email?: string | null; expires_at: string | null }
export interface CloudCluster {
  id: string;
  name: string;
  region: string;
  status: string;
  address: string | null;
  version: string | null;
  nodes: number | null;
  last_seen: string | null;
  created_at: string;
  /** The user who made it, when known. */
  created_by?: string | null;
  /** Its org is being deleted; no new runtime can be started meanwhile. */
  org_deleting?: boolean;
  /** Deletion tries so far; 0 while the first ask still runs. */
  delete_attempts?: number;
  last_delete_attempt_at?: string | null;
}

type Method = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

/** The Cluster a browser page is showing, from its `/dp/<id>/` base path. */
export function pageCluster(pathname = typeof location === "undefined" ? "" : location.pathname): string | null {
  const m = /^\/dp\/([A-Za-z0-9_-]+)\//.exec(pathname);
  return m ? m[1] : null;
}

/** Whether this window shows a Quark Cluster: from the desktop app, or a browser page at `/dp/<id>/`. */
export function onCluster(): boolean {
  return cloudControl() !== null;
}

/** The Quark Cloud this window can reach, or null when it is on this computer only. */
export function cloudControl(): string | null {
  const r = remoteConnection();
  if (r && remoteAvailable()) return r.control;
  if (isHostedPage() && pageCluster()) return location.origin;
  return null;
}

let browserToken: { token: string; until: number } | null = null;

async function browserSession(): Promise<string> {
  if (browserToken && Date.now() < browserToken.until) return browserToken.token;
  const r = await fetch("/v1/auth/web/session", { method: "POST", credentials: "same-origin" });
  if (!r.ok) throw new Error(r.status === 401 ? "Sign in to Quark Cloud again." : `Quark Cloud answered ${r.status}`);
  const v = (await r.json()) as { access_token: string; expires_in: number; session?: string | null };
  const seen = noteWebSession(v.session ?? null);
  // A different sign-in than the one this page loaded under: reload and never settle.
  if (seen === "changed") return reloadAndHang();
  // A first id arriving late: start afresh, and use nothing asked for before.
  if (seen === "unknown") { startFreshForUnknownWebSession(); throw new SigninMovedError(); }
  // Renew a minute early, so a call never leaves with a token about to lapse.
  browserToken = { token: v.access_token, until: Date.now() + Math.max(0, v.expires_in - 60) * 1000 };
  return v.access_token;
}

async function call<T>(method: Method, path: string, body?: unknown): Promise<T> {
  const control = cloudControl();
  if (!control) throw new Error("Not signed in to Quark Cloud.");
  if (remoteAvailable() && remoteConnection()) {
    const { invoke } = await import("@tauri-apps/api/core");
    return invoke<T>("remote_cloud", { control, method, path, body: body ?? null });
  }
  const send = async (token: string) => fetch(path, {
    method,
    credentials: "same-origin",
    headers: { Authorization: `Bearer ${token}`, ...(body === undefined ? {} : { "Content-Type": "application/json" }) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  let r = await send(await browserSession());
  if (r.status === 401) {
    browserToken = null;
    r = await send(await browserSession());
  }
  if (r.status === 204) return null as T;
  const text = await r.text();
  const v = text ? JSON.parse(text) : null;
  if (!r.ok) throw Object.assign(new Error(v?.error?.message ?? `Quark Cloud answered ${r.status}`), { code: v?.error?.code ?? null });
  return v as T;
}

const org = (id: string) => `/v1/orgs/${encodeURIComponent(id)}`;

/** Quark Cloud's own build (crates/quark-build), from `GET /healthz`; missing on Quark Clouds before it was reported. */
/** One Quark Cloud release (crates/quark-control/src/releases.rs): a deploy that changed what runs. */
export interface CloudRelease {
  id: string; version: string; commit: string; previous?: string | null; deployed_at: string;
  deployed_by?: string | null; hotfix?: boolean; changes: { pr?: number; title: string }[];
}
export interface CloudHealth { ok: boolean; version: string; release?: string | null; build?: { version: string; release: string; commit?: string; commits_after?: number; dirty?: boolean } }

export const cloud = {
  health: () => call<CloudHealth>("GET", "/healthz"),
  /** Quark Cloud's releases, newest first, and the one running; 404 on Quark Clouds from before releases. */
  releases: (limit = 10) => call<{ current: CloudRelease | null; releases: CloudRelease[] }>("GET", `/v1/releases?limit=${limit}`),
  me: () => call<{ user: CloudUser; orgs: CloudOrg[] }>("GET", "/v1/me"),
  members: (o: string) => call<{ members: OrgMember[] }>("GET", `${org(o)}/members`).then((r) => r.members),
  setRole: (o: string, user: string, role: OrgRole) => call<null>("PATCH", `${org(o)}/members/${encodeURIComponent(user)}`, { role }),
  removeMember: (o: string, user: string) => call<null>("DELETE", `${org(o)}/members/${encodeURIComponent(user)}`),
  invitations: (o: string) => call<{ invitations: OrgInvitation[] }>("GET", `${org(o)}/invitations`).then((r) => r.invitations),
  invite: (o: string, role: OrgRole, login?: string) => call<NewInvitation>("POST", `${org(o)}/invitations`, { role, login: login || null }),
  revokeInvitation: (o: string, id: string) => call<null>("DELETE", `${org(o)}/invitations/${encodeURIComponent(id)}`),
  clusters: (o: string) => call<{ data_planes: CloudCluster[] }>("GET", `${org(o)}/data-planes`).then((r) => r.data_planes),
  createCluster: (o: string, name: string) => call<{ data_plane: CloudCluster }>("POST", `${org(o)}/data-planes`, { name, region: "cluster" }),
  deleteCluster: (o: string, id: string) => call<null>("DELETE", `${org(o)}/data-planes/${encodeURIComponent(id)}`),
  /** The person's own agent sign-ins, kept at the Quark Cluster's edge: the same list the console's Your account shows. */
  myAgents: () => call<{ agents: MyAgent[]; ready: boolean }>("GET", "/v1/me/agents"),
  setMyAgent: (kind: string, key: string, method?: "subscription" | "api_key") =>
    call<null>("PUT", `/v1/me/agents/${encodeURIComponent(kind)}`, method ? { key, method } : { key }),
  removeMyAgent: (kind: string) => call<null>("DELETE", `/v1/me/agents/${encodeURIComponent(kind)}`),
  /** Codex with the person's ChatGPT plan: OpenAI's own sign-in page, finished by Quark Cloud. */
  startChatGpt: () => call<ChatGptCode>("POST", "/v1/me/agents/codex/chatgpt"),
  finishChatGpt: (c: ChatGptCode) => call<ChatGptFinish>("POST", "/v1/me/agents/codex/chatgpt/finish", { device_auth_id: c.device_auth_id, user_code: c.user_code }),
  startKiroSso: () => call<KiroCode>("POST", "/v1/me/agents/kiro/sso"),
  finishKiroSso: (c: KiroCode) => call<KiroFinish>("POST", "/v1/me/agents/kiro/sso/finish", { pending: c.pending }),
};

/** Quark Cloud's admin console, a web app of its own at `/console/`. */
export function consoleUrl(control: string): string {
  return `${control.replace(/\/$/, "")}/console/`;
}

/** The link an invited person opens to accept. */
export function invitationLink(control: string, code: string): string {
  return `${control.replace(/\/$/, "")}/invite/${encodeURIComponent(code)}`;
}
