// The daemon connection: its URL, request helper and error types.

export interface DaemonEvent<T = unknown> {
  seq: number; project_id?: string | null; type: string; ts: string; payload: T;
}

/** The daemon answered, but does not serve this endpoint yet (404/405/501). */
export class NotAvailable extends Error {
  constructor(public path: string) { super(`${path} is not available on this daemon yet`); }
}
/** Any other non-2xx answer. `message` is the daemon's `error.message` when it sent one. */
export class ApiError extends Error {
  constructor(public status: number, public code: string | null, message: string) { super(message); }
}

/** Initial contract for platform P4; adjust header name if workspace-gateway picks a different one. */
export const ASLEEP_HEADER = "x-quark-workspace-asleep";
export const WAKE_HEADER = "x-quark-wake";
/** On a 503 for a request the gateway kept from the Cluster, because a snapshot of it is being saved. */
export const SAVING_HEADER = "x-quark-saving";

/** Returned when the workspace gateway responds 503 with ASLEEP_HEADER. */
export class WorkspaceAsleepError extends ApiError {
  readonly asleep = true;
  constructor(message = "Workspace is asleep") {
    super(503, "workspace_asleep", message);
    this.name = "WorkspaceAsleepError";
  }
}

export const DEFAULT_DAEMON = "http://127.0.0.1:7380";
/** The `/v1` contract this app is built for (quark_systems::API_CONTRACT in quarkd). */
export const API_VERSION = 1;

/**
 * Why this app can't use a daemon serving contracts `apiMin`..`apiVersion`, or null when it
 * can. Daemons from before these fields existed serve only contract 1.
 */
export function apiMismatch(apiVersion: number | undefined, apiMin: number | undefined, daemonVersion: string): string | null {
  const newest = apiVersion ?? 1;
  const oldest = apiMin ?? Math.min(newest, 1);
  if (oldest <= API_VERSION && API_VERSION <= newest) return null;
  return API_VERSION < oldest
    ? `The daemon (Quark ${daemonVersion}) is newer than this app. Update the app.`
    : `The daemon (Quark ${daemonVersion}) is older than this app. Update or restart quarkd.`;
}
const STORAGE_KEY = "quark.daemon";
const REMOTE_KEY = "quark.remote";

/**
 * One connection per window: a window opened with `?connection=<id>` (the switcher's New
 * window) shows that connection and keeps any switch in its own sessionStorage, so the
 * main window and the next launch keep theirs.
 */
const WINDOW_KEY = "quark.window.connection";
interface WindowConnection { daemon: string; remote: RemoteConnection | null }
function windowConnection(): WindowConnection | null {
  if (typeof location === "undefined") return null;
  try {
    const saved = sessionStorage.getItem(WINDOW_KEY);
    if (saved) return JSON.parse(saved) as WindowConnection;
  } catch { /* no session storage */ }
  const id = new URLSearchParams(location.search).get("connection");
  return id ? resolveConnection(id) : null;
}

/** Where a connection id leads: its listed address, or what the id itself says. */
function resolveConnection(id: string): WindowConnection | null {
  if (id === "local") return { daemon: DEFAULT_DAEMON, remote: null };
  try {
    const list = JSON.parse(localStorage.getItem("quark.connections") ?? "[]") as
      { id: string; kind: string; address: string; control?: string; cluster?: string; name?: string }[];
    const c = list.find((x) => x.id === id);
    if (c) {
      return {
        daemon: c.address.replace(/\/$/, ""),
        remote: c.kind === "cloud" && c.control && c.cluster ? { control: c.control, dataPlane: c.cluster, name: c.name } : null,
      };
    }
  } catch { /* unreadable list */ }
  // A Cluster not in this page's copy yet: its first token names its address.
  const cloud = /^cloud:(.+)\|([^|]+)$/.exec(id);
  if (cloud) return { daemon: DEFAULT_DAEMON, remote: { control: cloud[1], dataPlane: cloud[2] } };
  if (id.startsWith("daemon:")) return { daemon: id.slice("daemon:".length), remote: null };
  return null;
}

/** The connection the main window opens on when Quark starts: an id, or unset for the last one used. */
export const LAUNCH_KEY = "quark.launch";
const LAUNCHED_KEY = "quark.launched";
/** The desktop app's first window; the shell opens the others as `window-<n>`. */
export function windowLabel(): string | null {
  if (typeof window === "undefined") return null;
  const t = (window as unknown as { __TAURI_INTERNALS__?: { metadata?: { currentWindow?: { label?: string } } } }).__TAURI_INTERNALS__;
  return t?.metadata?.currentWindow?.label ?? null;
}
function isMainWindow(): boolean {
  return windowLabel() === "main";
}

/**
 * Whether two addresses name the same place, however they were written: a host's
 * capitals, a default port and a trailing slash do not matter. Addresses the app
 * stores come from `parseAddress` (origin, default port already dropped), but
 * callers also pass what a window was opened with or what the shell reported.
 */
export function sameAddress(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  const key = (v: string): string | null => {
    try {
      const u = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(v.trim()) ? v.trim() : `https://${v.trim()}`);
      return `${u.protocol}//${u.host.toLowerCase()}${u.pathname.replace(/\/+$/, "")}`;
    } catch {
      return v.trim().toLowerCase().replace(/\/+$/, "") || null;
    }
  };
  const ka = key(a), kb = key(b);
  return !!ka && ka === kb;
}
/**
 * Puts the main window on the connection chosen for when Quark starts, once per launch: a
 * reload, or a window opened on a connection or a `?daemon=` address, keeps where it is.
 */
function applyLaunchChoice() {
  if (!isMainWindow() || isHostedPage()) return;
  try {
    if (sessionStorage.getItem(LAUNCHED_KEY)) return;
    sessionStorage.setItem(LAUNCHED_KEY, "1");
    const id = localStorage.getItem(LAUNCH_KEY);
    if (!id || new URLSearchParams(location.search).has("daemon")) return;
    const c = resolveConnection(id);
    if (!c) return;
    localStorage.setItem(STORAGE_KEY, c.daemon);
    if (c.remote) localStorage.setItem(REMOTE_KEY, JSON.stringify(c.remote));
    else localStorage.removeItem(REMOTE_KEY);
  } catch { /* storage unavailable: the last one used */ }
}
const fromWindow = windowConnection();
const windowScoped = !!fromWindow;
if (!windowScoped) applyLaunchChoice();
function saveWindow() {
  try { sessionStorage.setItem(WINDOW_KEY, JSON.stringify({ daemon, remote })); } catch { /* not kept */ }
}

/** Whether the page was served from quarkd's hosted listener (same-origin only). */
export function isHostedPage(): boolean {
  return typeof document !== "undefined" && !!document.querySelector('meta[name="quark-hosted"]');
}

/**
 * A hosted page's daemon: the origin plus the page's own directory, so the app also works
 * under a base path (a Quark Cluster behind Quark Cloud at `/dp/<id>/`). The app has no URL
 * routes, so the page is always at its base.
 */
export function hostedDaemon(): string {
  if (typeof location === "undefined") return "";
  const dir = (location.pathname ?? "/").replace(/[^/]*$/, "");
  return (location.origin + dir).replace(/\/$/, "");
}

function initialDaemon(): string {
  if (fromWindow && !isHostedPage()) return fromWindow.daemon;
  if (isHostedPage()) return hostedDaemon();
  const fromQuery = typeof location !== "undefined" ? new URLSearchParams(location.search).get("daemon") : null;
  let saved: string | null = null;
  try { saved = localStorage.getItem(STORAGE_KEY); } catch { /* storage unavailable */ }
  return (fromQuery ?? saved ?? DEFAULT_DAEMON).replace(/\/$/, "");
}

let daemon = initialDaemon();
export function daemonUrl(): string {
  if (isHostedPage()) return hostedDaemon();
  return daemon;
}
export function wsUrl(path: string) { return daemonUrl().replace(/^http/, "ws") + path; }
/** Point the app at another daemon and remember it for this viewer. */
export function setDaemonUrl(url: string) {
  if (isHostedPage()) return;
  switching(() => {
    daemon = url.trim().replace(/\/$/, "") || DEFAULT_DAEMON;
    if (windowScoped) saveWindow();
    else try { localStorage.setItem(STORAGE_KEY, daemon); } catch { /* storage unavailable */ }
  });
}

let onAuthExpired: ((code: string | null) => void) | null = null;
/** Told of every 401, with the reason's code when the daemon gave one. */
export function setAuthExpiredHandler(fn: ((code: string | null) => void) | null) { onAuthExpired = fn; }

/**
 * Whether a refusal means this device signs in with a code (`quarkd pair`): it has not yet, or
 * its sign-in was ended.
 */
export function needsCode(code: string | null | undefined): boolean {
  return code === "pairing_required" || code === "device_signed_out";
}
/** The code of a refusal, leaving `r` to be read again. */
export async function errorCode(r: Response): Promise<string | null> {
  const j = await r.clone().json().catch(() => null) as { error?: { code?: unknown } } | null;
  return typeof j?.error?.code === "string" ? j.error.code : null;
}

let onWorkspaceAsleep: (() => void) | null = null;
export function setWorkspaceAsleepHandler(fn: (() => void) | null) { onWorkspaceAsleep = fn; }

let onSaving: (() => void) | null = null;
/** Told whenever an answer says a snapshot is being saved. */
export function setSavingHandler(fn: (() => void) | null) { onSaving = fn; }
/** Longer than the gateway lets a snapshot take. */
const SAVING_FOR_MS = 300_000;
const SAVING_EVERY_MS = 1_000;

export const enc = (s: string) => encodeURIComponent(s);

// ---- remote data planes (docs/engine/remote-control-plane.md) ----
// Signed in to a control plane, the app talks to one of its data planes' cores. The
// desktop shell owns the sign-in and the refresh token (src-tauri/src/remote.rs); the
// page only ever holds short-lived data-plane tokens, asked for per call.

/** Where a remote connection points: a control plane and one of its data planes. */
export interface RemoteConnection { control: string; dataPlane: string; name?: string }
export interface DataPlaneToken { token: string; address: string | null; role: string | null; expires_in: number }
type TokenSource = (conn: RemoteConnection, fresh: boolean) => Promise<DataPlaneToken>;

function loadRemote(): RemoteConnection | null {
  try {
    const v = JSON.parse(localStorage.getItem(REMOTE_KEY) ?? "null");
    return v && typeof v.control === "string" && typeof v.dataPlane === "string" ? v : null;
  } catch { return null; }
}
let remote: RemoteConnection | null = fromWindow ? fromWindow.remote : loadRemote();
if (windowScoped) saveWindow();
/** Whether this window keeps its own connection (opened on one by New window). */
export function windowHasOwnConnection() { return windowScoped; }
let tokenSource: TokenSource | null = null;
export function remoteConnection() { return remote; }
/** What kind of backend this window is connected to: this computer's quarkd, a hosted workspace, or a Quark Cluster through Quark Cloud. */
export type ConnectionKind = "local" | "hosted" | "cloud";
export function connectionKind(): ConnectionKind {
  if (remote) return "cloud";
  return isHostedPage() ? "hosted" : "local";
}

/**
 * A stable id for the connection this window shows, used to keep client state
 * (drafts, read marks, last route) per connection: `local` for this computer's
 * quarkd, `daemon:<url>` for another address typed in, `hosted:<origin>` for a
 * hosted page, `cloud:<control>|<cluster>` for a Quark Cluster.
 */
export function connectionId(): string {
  if (remote) return `cloud:${remote.control.replace(/\/$/, "")}|${remote.dataPlane}`;
  if (isHostedPage()) return `hosted:${hostedDaemon()}`;
  return daemon === DEFAULT_DAEMON ? "local" : `daemon:${daemon}`;
}

/** Thrown to a call whose window moved to another connection while it waited; it says nothing about the new one. */
export class ConnectionMovedError extends Error {
  constructor() {
    super("The window moved to another connection");
    this.name = "ConnectionMovedError";
  }
}

/**
 * Requests belong to the sign-in they were made under. `start()` raises this
 * counter when a new sign-in begins here, before anything is asked again, so a
 * request that was waiting (held by a saving snapshot, or waiting on a token)
 * can tell its answer came back under a different sign-in and stop quietly.
 */
let clientSignin = 0;
export function beginSignin() { clientSignin++; }
export function currentSignin() { return clientSignin; }
export function signinMovedSince(since: number) { return clientSignin !== since; }

/** Thrown to a call whose sign-in changed while it waited; it says nothing about the new one. */
export class SigninMovedError extends Error {
  constructor() {
    super("The sign-in changed");
    this.name = "SigninMovedError";
  }
}

type ConnectionListener = (prev: string, next: string) => void;
const connectionListeners = new Set<ConnectionListener>();
/** Called after the window moves to another connection, with the old and new ids. */
export function onConnectionChange(fn: ConnectionListener): () => void {
  connectionListeners.add(fn);
  return () => { connectionListeners.delete(fn); };
}
let switchDepth = 0;
/** Runs `change`, then tells listeners once if the connection id moved (nested calls count once). */
function switching(change: () => void) {
  const prev = connectionId();
  switchDepth++;
  try { change(); } finally { switchDepth--; }
  if (switchDepth > 0) return;
  const next = connectionId();
  if (next !== prev) connectionListeners.forEach((l) => l(prev, next));
}

/** A token for `conn`, whichever connection the window shows: checking one never moves the window. */
export async function tokenFor(conn: RemoteConnection): Promise<DataPlaneToken> {
  if (!tokenSource) throw new Error("Only the desktop app can sign in to Quark Cloud");
  return tokenSource(conn, false);
}

/** How tokens are minted (the desktop shell's `remote_token`; tests pass their own). */
export function setTokenSource(f: TokenSource | null) { tokenSource = f; }
/** Use a remote data plane at `address` from now on, or go back to a local daemon (null). */
export function setRemoteConnection(conn: RemoteConnection | null, address?: string) {
  switching(() => {
    remote = conn;
    if (!windowScoped) {
      try {
        if (conn) localStorage.setItem(REMOTE_KEY, JSON.stringify(conn));
        else localStorage.removeItem(REMOTE_KEY);
      } catch { /* storage unavailable */ }
    }
    setDaemonUrl(conn ? (address ?? daemon) : DEFAULT_DAEMON);
  });
}

/** What Quark Cloud's refusals of a sign-in say. */
export const SIGNED_OUT = /not signed in|signed out|sign in again/i;
function signedOut(message: string): ApiError {
  onAuthExpired?.("not_signed_in");
  return new ApiError(401, "not_signed_in", message);
}

/** A token for the current data plane, or null on a local daemon. */
export async function remoteToken(fresh = false): Promise<string | null> {
  if (!remote) return null;
  if (!tokenSource) throw signedOut("Sign in again to reach this data plane");
  // A token or a refusal that arrives after the window switched belongs to the connection it
  // left: acting on it would pull the new one to the old address, or mark it signed out.
  const asked = connectionId();
  const askedSignin = currentSignin();
  let t: DataPlaneToken;
  try {
    t = await tokenSource(remote, fresh);
  } catch (e) {
    if (signinMovedSince(askedSignin)) throw new SigninMovedError();
    if (connectionId() !== asked) throw new ConnectionMovedError();
    // Quark Cloud refused the sign-in (revoked or expired refresh token): the connection's
    // credential is gone, not the app's. Anything else (Quark Cloud unreachable) is passed on.
    const msg = String((e as Error)?.message ?? e);
    if (SIGNED_OUT.test(msg)) throw signedOut(msg);
    throw e;
  }
  if (signinMovedSince(askedSignin)) throw new SigninMovedError();
  if (connectionId() !== asked) throw new ConnectionMovedError();
  if (t.address && t.address.replace(/\/$/, "") !== daemon) setDaemonUrl(t.address);
  return t.token;
}

// ---- a Quark at its own address (docs/engine/hosted-listener.md) ----
// This computer signs in there once with a code. The desktop shell keeps the token, which
// QuarkBar shares; a page the Quark served itself has a cookie instead, and never sees it.

type DeviceTokenSource = (address: string) => Promise<string | null>;
let deviceTokenSource: DeviceTokenSource | null = null;
const deviceTokens = new Map<string, string | null>();
/** Where sign-ins with a code are kept (the desktop shell's `pairing_token`; tests pass their own). */
export function setDeviceTokenSource(f: DeviceTokenSource | null) { deviceTokenSource = f; deviceTokens.clear(); deviceTokenGens.clear(); }

/** A read's generation per address: an answer from before a forget or a source change is not kept. */
const deviceTokenGens = new Map<string, number>();
/** This computer's token for the Quark at `address`, or null when it hasn't signed in there. */
export async function deviceToken(address: string, fresh = false): Promise<string | null> {
  if (!deviceTokenSource || address === DEFAULT_DAEMON || isHostedPage()) return null;
  const known = deviceTokens.get(address);
  if (known !== undefined && !fresh) return known;
  const gen = (deviceTokenGens.get(address) ?? 0) + 1;
  deviceTokenGens.set(address, gen);
  const source = deviceTokenSource;
  const t = (await source(address)) || null;
  if (deviceTokenGens.get(address) === gen && deviceTokenSource === source) deviceTokens.set(address, t);
  return t;
}
/** Forgets what was read of `address`'s sign-in, after it began or ended. */
export function forgetDeviceToken(address: string) { deviceTokens.delete(address); deviceTokenGens.set(address, (deviceTokenGens.get(address) ?? 0) + 1); }

/**
 * `fetch` for the daemon's own URLs: carries the data plane's token when remote, or this
 * computer's own for a Quark at another address, and
 * asks for a fresh one once if the core refuses it. A request the gateway didn't pass on
 * because a snapshot is being saved is sent again until it is through, so nothing a person
 * sends then is lost; only the health check, which is how the app follows that, is answered.
 */
export async function daemonFetch(url: string, init: RequestInit = {}): Promise<Response> {
  // The token goes only to the data plane itself, never to another host.
  const asked = connectionId();
  const askedSignin = currentSignin();
  const own = url === daemon || url.startsWith(daemon + "/");
  const at = daemon;
  const moved = () => own && signinMovedSince(askedSignin);
  const guard = () => { if (moved()) throw new SigninMovedError(); };
  let sent: string | null = null;
  const send = async (fresh: boolean) => {
    const token = !own ? null : remote ? await remoteToken(fresh) : await deviceToken(at);
    guard();
    sent = token;
    const headers = new Headers(init.headers);
    if (token) headers.set("authorization", `Bearer ${token}`);
    const r = await fetch(url, { ...init, headers });
    guard();
    if (token) noteSocketAuth(url, r);
    return r;
  };
  const until = Date.now() + SAVING_FOR_MS;
  for (;;) {
    let r = await send(false);
    if (r.status === 401 && own && connectionId() === asked) {
      // Another app on this computer may have signed in again since the token was read.
      if (remote || (await deviceToken(at, true)) !== sent) r = await send(true);
    }
    if (r.status !== 503 || r.headers.get(SAVING_HEADER) !== "1" || connectionId() !== asked) return r;
    guard();
    onSaving?.();
    if (url === daemonUrl() + "/v1/health" || Date.now() >= until) return r;
    await new Promise((done) => setTimeout(done, SAVING_EVERY_MS));
    if (init.signal?.aborted || connectionId() !== asked) return r;
    guard();
  }
}

/**
 * The servers (by origin and `/dp/<id>`) that take a WebSocket's token as a subprotocol, as
 * their latest answer said (`X-Quark-Socket-Auth`).
 */
const socketAuth = new Map<string, boolean>();
const serverOf = (url: string) => {
  const u = new URL(url);
  return u.origin + (/^\/dp\/[^/]+/.exec(u.pathname)?.[0] ?? "");
};
function noteSocketAuth(url: string, r: Response) {
  const server = serverOf(url);
  const says = r.headers.get("x-quark-socket-auth");
  // A Cluster's core says "core" even behind a gateway too old to read the token there.
  const yes = says === "gateway" || (says === "core" && !server.includes("/dp/"));
  if (yes || r.ok) socketAuth.set(server, yes);
}

/**
 * What to open a WebSocket for `path` with. When remote it needs a fresh token (another address, this computer's), and a webview
 * can't set headers on it: the token goes as a subprotocol, never in the URL, which every
 * server and proxy on the way may log. Only a Quark Cloud from before that gets it there.
 */
export async function socketTo(path: string): Promise<{ url: string; protocols?: string[] }> {
  const token = remote ? await remoteToken(true) : await deviceToken(daemon);
  const url = wsUrl(path);
  if (!token) return { url };
  if (!socketAuth.has(serverOf(daemon))) await daemonFetch(daemon + "/v1/health");
  const byProtocol = socketAuth.get(serverOf(daemon));
  // Not a guess: a wrong one would put the token in a URL. The caller tries again.
  if (byProtocol === undefined) throw new Error("Cannot reach the daemon");
  if (byProtocol) return { url, protocols: ["quark.v1", `bearer.${token}`] };
  return { url: url + (path.includes("?") ? "&" : "?") + `access_token=${enc(token)}` };
}

/** A Blob body is sent as is, with its own type; anything else as JSON. */
/**
 * One call to the daemon. A 202 or 204 resolves to `undefined` unless `accepted` asks
 * for a 202's body (a sent coordinator message's id and state).
 */
export interface ReqOptions {
  /** Keep a 501's error code as an ApiError instead of turning it into NotAvailable. */
  keep501Code?: boolean;
  /** Do not tell the action observer about this call. */
  quiet?: boolean;
}

export async function req<T>(
  method: string,
  path: string,
  body?: unknown,
  accepted = false,
  headers?: Record<string, string>,
  options?: ReqOptions,
): Promise<T> {
  return reqAt<T>(daemonUrl(), method, path, body, accepted, headers, options);
}

/**
 * The daemon on this computer: the app's own updates (the app and QuarkBar) are this
 * computer's, so they go there even while the app shows a cloud data plane.
 */
export function localDaemonUrl(): string { return remote ? DEFAULT_DAEMON : daemonUrl(); }
export function localReq<T>(method: string, path: string, body?: unknown): Promise<T> {
  return reqAt<T>(localDaemonUrl(), method, path, body);
}

let actionObserver: ((method: string, path: string, ok: boolean) => void) | null = null;
/** Told of every daemon call `req` makes (product analytics counts the changes). */
export function observeActions(fn: ((method: string, path: string, ok: boolean) => void) | null) {
  actionObserver = fn;
}

async function reqAt<T>(
  base: string,
  method: string,
  path: string,
  body?: unknown,
  accepted = false,
  headers?: Record<string, string>,
  options?: ReqOptions,
): Promise<T> {
  const asked = connectionId();
  const askedSignin = currentSignin();
  // Only requests to the shown daemon belong to its sign-in; a request to this
  // computer while a remote connection is shown is not made under that sign-in.
  const own = base === daemonUrl();
  const guard = () => { if (own && signinMovedSince(askedSignin)) throw new SigninMovedError(); };
  const raw = body instanceof Blob;
  const r = await daemonFetch(base + path, {
    method,
    headers: {
      accept: "application/json",
      ...(raw ? { "content-type": body.type || "application/octet-stream" }
        : body !== undefined ? { "content-type": "application/json" } : {}),
      ...headers,
    },
    body: raw ? body : body !== undefined ? JSON.stringify(body) : undefined,
  });
  guard();
  if (!options?.quiet) actionObserver?.(method, path, r.ok);
  const here = connectionId() === asked;
  if (r.status === 401 && here) {
    onAuthExpired?.(await errorCode(r));
  }
  if (r.status === 503) {
    const asleepHdr = r.headers.get(ASLEEP_HEADER)?.trim();
    if (asleepHdr && asleepHdr !== "0" && asleepHdr.toLowerCase() !== "false") {
      if (here) onWorkspaceAsleep?.();
      throw new WorkspaceAsleepError();
    }
  }
  if (r.status === 404 || r.status === 405 || r.status === 501) {
    // A 404 with a daemon error body naming a missing entity is a real "not found", not a missing route.
    const err = await r.json().catch(() => null);
    guard();
    if (r.status === 501 && options?.keep501Code) {
      throw new ApiError(501, typeof err?.error?.code === "string" ? err.error.code : null,
        typeof err?.error?.message === "string" ? err.error.message : `Request failed (501)`);
    }
    if (r.status === 404 && err?.error?.code && err.error.code !== "route_not_found") {
      throw new ApiError(404, err.error.code, err.error.message ?? "not found");
    }
    throw new NotAvailable(path);
  }
  if (!r.ok) {
    const text = await r.text().catch(() => "");
    guard();
    let code: string | null = null, message = text || r.statusText;
    try {
      const j = JSON.parse(text);
      code = j?.error?.code ?? null;
      message = j?.error?.message ?? (typeof j?.error === "string" ? j.error : message);
    } catch { /* not JSON */ }
    throw new ApiError(r.status, code, `${message} (${r.status})`);
  }
  if (r.status === 202 && accepted) {
    const text = await r.text().catch(() => "");
    guard();
    try { return (text ? JSON.parse(text) : undefined) as T; } catch { return undefined as T; }
  }
  if (r.status === 202 || r.status === 204) return undefined as T;
  const ct = r.headers.get("content-type") ?? "";
  if (ct.includes("json")) { const v = await r.json(); guard(); return v as T; }
  const text = await r.text(); guard(); return text as unknown as T;
}

const te = new TextEncoder();
export function utf8ToB64(s: string): string {
  const bytes = te.encode(s);
  let bin = "";
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return btoa(bin);
}
export function b64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}
