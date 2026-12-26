// The connections this app has used, and client state kept per connection
// (plans: client connections design, step 2). A connection is a named way to
// reach one quarkd: this computer's (Local), a hosted workspace (Hosted), or a
// Quark Cluster through Quark Cloud (Cloud). Today's owners stay as they are
// (the daemon URL and `quark.remote` in client.ts, the desktop shell's
// sign-in); this module only lists what was used and scopes state to it.
//
// In the desktop app the list is the one QuarkBar shares (step 3): the shell
// keeps it in connections.json (crates/quark-client) and says when any app
// changes it. localStorage holds a copy so the list reads synchronously; a
// plain browser has only that copy.
import { ASLEEP_HEADER, apiMismatch, connectionId, connectionKind, daemonUrl, DEFAULT_DAEMON, deviceToken, errorCode, isHostedPage, LAUNCH_KEY, needsCode, onConnectionChange,
  remoteConnection, setDaemonUrl, setRemoteConnection, SIGNED_OUT, tokenFor, type ConnectionKind } from "./api/client";

export interface Connection {
  id: string;
  kind: ConnectionKind;
  /** What to call it: `custom_name` when the person gave it one, else its own name. */
  name: string;
  /** The name the person gave it; empty for its own. */
  custom_name?: string;
  /** What it is called without one: the Cluster's name in Quark Cloud. */
  own_name?: string;
  /** The daemon's address (Local, Hosted) or the Cluster's last known address (Cloud). */
  address: string;
  /** Quark Cloud's URL and the Cluster's id, for Cloud. */
  control?: string;
  cluster?: string;
  last_used: string;
  /** What a client last saw of it: signed in, asleep, an error, how many projects. Shared with QuarkBar. */
  state?: { signed_in?: boolean; asleep?: boolean; last_error?: string | null; projects?: number; updated_at?: string };
}

const LIST_KEY = "quark.connections";
const SCOPE = "quark.c.";
const MIGRATED_KEY = "quark.c.migrated";

/**
 * Per-Project and per-object state written before connections had scopes. On
 * first start it moves under the connection the window was showing.
 */
const LEGACY_PREFIXES = [
  "quark.draft.", "quark.attachments.", "quark.viewed.", "quark.overview.seen.", "quark.openInFolder.",
];
const LEGACY_KEYS = ["quark.sideChatsRead", "quark.projectPanel"];

/** `quark.c.<connection>.<name>`: where `name` is kept for the current connection. */
export function scopedKey(name: string, id: string = connectionId()): string {
  return `${SCOPE}${encodeURIComponent(id)}.${name}`;
}

function read(): Connection[] {
  try {
    const v = JSON.parse(localStorage.getItem(LIST_KEY) ?? "[]");
    return Array.isArray(v) ? v.filter((c) => c && typeof c.id === "string") : [];
  } catch { return []; }
}

function write(list: Connection[]) {
  try { localStorage.setItem(LIST_KEY, JSON.stringify(list)); } catch { /* not remembered */ }
  listeners.forEach((f) => f());
}

// ---- the list shared with QuarkBar (desktop app only) ----------------------

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
const listeners = new Set<() => void>();

function shell(): { invoke: Invoke } | null {
  if (typeof window === "undefined") return null;
  const t = (window as unknown as { __TAURI_INTERNALS__?: { invoke?: Invoke } }).__TAURI_INTERNALS__;
  return typeof t?.invoke === "function" ? { invoke: t.invoke.bind(t) as Invoke } : null;
}

/** Calls the list's change listeners (the switcher re-reads). Returns an unsubscribe. */
export function onConnectionsChanged(f: () => void): () => void {
  listeners.add(f);
  return () => { listeners.delete(f); };
}

/** Takes the shared list into the local copy. */
export async function syncConnections(): Promise<void> {
  const sh = shell();
  if (!sh) return;
  try {
    const list = await sh.invoke<Connection[]>("connections_list");
    if (Array.isArray(list)) write(list);
  } catch { /* the shell is older than the shared list */ }
}

function share(cmd: string, args: Record<string, unknown>) {
  const sh = shell();
  if (sh) void sh.invoke(cmd, args).catch(() => { /* kept locally */ });
}

/** Records what this window sees of a connection, for QuarkBar and other windows. */
export function reportConnectionState(state: NonNullable<Connection["state"]>, id: string = connectionId()) {
  const stamped = { ...state, updated_at: new Date().toISOString() };
  const list = read();
  const c = list.find((x) => x.id === id);
  if (!c) return;
  const old = c.state ?? {};
  if ((Object.keys(state) as (keyof typeof state)[]).every((k) => old[k] === state[k])) return;
  c.state = { ...c.state, ...stamped };
  write(list);
  share("connections_set_state", { id, state: stamped });
}

/** This computer's name in the list, whatever an older app wrote there. */
const HERE = "This computer";

/** The connection this window shows now. */
export function currentConnection(): Connection {
  const id = connectionId();
  const kind = connectionKind();
  const remote = remoteConnection();
  const address = daemonUrl();
  const listed = read().find((c) => c.id === id);
  const c: Connection = {
    id, kind, name: "", address,
    ...(listed?.custom_name ? { custom_name: listed.custom_name } : {}),
    ...(remote ? { control: remote.control, cluster: remote.dataPlane, own_name: listed?.own_name ?? remote.name ?? remote.dataPlane } : {}),
    last_used: new Date().toISOString(),
  };
  return { ...c, name: nameOf(c) };
}

function hostName(url: string): string {
  try { return new URL(url).host; } catch { return url; }
}

/** The name to show: the person's own, else the Cluster's, else the address. This computer is always "This computer". */
function nameOf(c: Connection): string {
  if (c.id === "local") return HERE;
  return c.custom_name || (c.kind === "cloud" ? c.own_name || c.name || "Quark Cloud" : hostName(c.address));
}

/** This computer's quarkd, for a list that has not recorded it (an app first used signed in to Quark Cloud). */
const LOCAL: Connection = { id: "local", kind: "local", name: HERE, address: DEFAULT_DAEMON, last_used: "" };

const RANK = (c: Connection) => (c.id === "local" ? 0 : c.kind === "cloud" ? 1 : 2);

/**
 * Every connection this app can show, in an order that does not move as they are used, so
 * ⌘1, ⌘2 keep their meaning: this computer, then Quark Cloud, then other addresses, by name.
 * In the desktop app this computer is always one of them, so there is always a way back to it.
 */
export function listConnections(): Connection[] {
  const list = read().map((c) => ({ ...c, name: nameOf(c) }));
  if (shell() && !list.some((c) => c.id === LOCAL.id)) list.push(LOCAL);
  // A hosted workspace opens in its own page until pairing lands.
  return list.filter((c) => c.kind !== "hosted" || c.id === connectionId())
    .sort((a, b) => RANK(a) - RANK(b) || a.name.localeCompare(b.name) || a.id.localeCompare(b.id));
}

function put(c: Connection) {
  write([c, ...read().filter((x) => x.id !== c.id)]);
  share("connections_upsert", { connection: c });
}

/** Records the current connection as used now. */
export function rememberConnection(c: Connection = currentConnection()) {
  const old = read().find((x) => x.id === c.id);
  put(old?.state && !c.state ? { ...c, state: old.state } : c);
}

let staying = false;

/**
 * Moves this window to `c`, where it was left. `stay` keeps the screen it is on (the Connections
 * screen). The caller restarts the event stream (`start()`).
 */
export function switchTo(c: Connection, stay = false) {
  staying = stay;
  try { move(c); } finally { staying = false; }
}

function move(c: Connection) {
  if (c.kind === "cloud" && c.control && c.cluster) {
    setRemoteConnection({ control: c.control, dataPlane: c.cluster, name: c.name }, c.address);
  } else if (c.kind !== "hosted") {
    // Local or another daemon address. A hosted workspace opens in its own page until pairing lands.
    setRemoteConnection(null);
    setDaemonUrl(c.id === "local" ? DEFAULT_DAEMON : c.address);
  }
}

/** Opens `c` in a new window of the desktop app, leaving this one where it is. */
export async function openInNewWindow(c: Connection): Promise<boolean> {
  const sh = shell();
  if (!sh) return false;
  await sh.invoke("open_window", { connection: c.id });
  return true;
}

/** Whether this page can show other connections. One served by a hosted quarkd belongs to that quarkd. */
export function canSwitch(): boolean { return !isHostedPage(); }

/** Whether the desktop app can open more windows. */
export function canOpenWindows(): boolean { return !!shell(); }

/** Lists every Cluster a Quark Cloud sign-in reaches, so the switcher offers them. Returns their entries. */
export function rememberClusters(control: string, clusters: { id: string; name: string; address: string | null }[]): Connection[] {
  const base = control.trim().replace(/\/$/, "");
  return clusters.map((dp) => {
    const id = `cloud:${base}|${dp.id}`;
    const old = read().find((x) => x.id === id);
    const c: Connection = {
      ...(old ?? { last_used: "" }), id, kind: "cloud", name: "", own_name: dp.name, address: dp.address ?? old?.address ?? "",
      control: base, cluster: dp.id, state: { ...old?.state, signed_in: true, last_error: null, updated_at: new Date().toISOString() },
    };
    c.name = nameOf(c);
    put(c);
    return c;
  });
}

/** The id of a quarkd at `address`: this computer's own, or another address. */
export function addressId(address: string): string {
  return address === DEFAULT_DAEMON ? "local" : `daemon:${address}`;
}

/**
 * Whether `hostname` is a machine's full name on a Tailscale network, `<machine>.<tailnet>.ts.net`.
 * Tailscale encrypts everything sent to it, so plain http is safe there. Its short name or
 * 100.x address can't be told from another network's, so those don't count. The desktop app's
 * content security policy (tauri.conf.json) and Info.plist allow the same names.
 */
function onTailnet(hostname: string): boolean {
  return /^[^.]+\.[^.]+\.ts\.net$/.test(hostname);
}

/**
 * A typed address as the app keeps it, or why it can't be one. Plain http is only for this
 * computer and, for a quarkd, a Tailscale name: the desktop app refuses it elsewhere, and a
 * token must not travel over it. Quark Cloud's sign-in always needs https away from this computer.
 */
export function parseAddress(typed: string, kind: "cloud" | "address" = "address"): { address: string } | { problem: string } {
  const text = typed.trim();
  if (!text) return { problem: "Enter an address." };
  let u: URL;
  try { u = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(text) ? text : (/^(localhost|127\.0\.0\.1)([:/]|$)/i.test(text) ? "http://" : "https://") + text); }
  catch { return { problem: "That isn't an address. It looks like https://quark.example.com." }; }
  if (u.protocol !== "https:" && u.protocol !== "http:") return { problem: "The address starts with https://." };
  const here = /(^|\.)localhost$/.test(u.hostname) || u.hostname === "127.0.0.1";
  if (u.protocol === "http:" && !here && !(kind === "address" && onTailnet(u.hostname))) {
    return { problem: kind === "cloud" ? "Use https:// for an address that isn't on this computer."
      : "Use https:// for an address that isn't on this computer. Over Tailscale, http:// works with the machine's full name, ending in .ts.net." };
  }
  return { address: (u.origin + u.pathname).replace(/\/+$/, "") };
}

/** Lists another quarkd address without moving this window to it. */
export function addAddress(address: string, name = ""): Connection {
  const c: Connection = { id: addressId(address), kind: "local", name: "", address, last_used: "", custom_name: name.trim() };
  c.name = nameOf(c);
  put(c);
  return c;
}

/** Calls `c` something else; an empty name goes back to its own. */
export function renameConnection(c: Connection, name: string): Connection {
  const next: Connection = { ...c, custom_name: name.trim(), ...(c.kind === "cloud" ? { own_name: c.own_name ?? c.name } : {}) };
  next.name = nameOf(next);
  put(next);
  return next;
}

/** Moves an entry (not a Cloud one) to another address, with the drafts and places kept for it. The caller restarts a window that shows it. */
export function changeAddress(c: Connection, address: string): Connection {
  const next: Connection = { ...c, id: addressId(address), address, state: undefined };
  if (next.id === c.id) return c;
  next.name = nameOf(next);
  const shown = connectionId() === c.id;
  try {
    const from = scopedKey("", c.id);
    for (const k of Object.keys(localStorage)) {
      if (k.startsWith(from)) localStorage.setItem(scopedKey(k.slice(from.length), next.id), localStorage.getItem(k)!);
    }
  } catch { /* storage unavailable */ }
  put(next);
  if (launchChoice() === c.id) setLaunchChoice(next.id);
  if (shown) switchTo(next, true);
  forgetConnection(c.id);
  return next;
}

/** The connection the app opens on when it starts, or null for the last one used. */
export function launchChoice(): string | null {
  try { return localStorage.getItem(LAUNCH_KEY); } catch { return null; }
}
export function setLaunchChoice(id: string | null) {
  try { if (id) localStorage.setItem(LAUNCH_KEY, id); else localStorage.removeItem(LAUNCH_KEY); } catch { /* not kept */ }
  listeners.forEach((f) => f());
}

/** What a check of a connection found. */
export interface ConnectionCheck {
  state: "ok" | "asleep" | "signed_out" | "down";
  /** The Quark version that answered. */
  version?: string;
  /** Why this app can't use that version, when it can't. */
  mismatch?: string | null;
  /** Why nothing useful answered. */
  detail?: string;
  /** With `signed_out`: this device signs in with a code. */
  needsCode?: boolean;
}

const CHECK_MS = 8_000;

function within<T>(ms: number, p: Promise<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error("No answer in time")), ms);
    p.then(resolve, reject).finally(() => clearTimeout(t));
  });
}

/** Asks `c` how it is, without moving any window to it, and records what it said. */
export async function checkConnection(c: Connection): Promise<ConnectionCheck> {
  const r = await ask(c);
  if (r.state === "ok") reportConnectionState({ asleep: false, last_error: null, ...(c.id !== "local" ? { signed_in: true } : {}) }, c.id);
  else if (r.state === "asleep") reportConnectionState({ asleep: true, signed_in: true, last_error: null }, c.id);
  else if (r.state === "signed_out") reportConnectionState({ signed_in: false }, c.id);
  else reportConnectionState({ last_error: r.detail ?? "Nothing answered" }, c.id);
  return r;
}

async function ask(c: Connection): Promise<ConnectionCheck> {
  let address = c.address;
  const headers: Record<string, string> = { accept: "application/json" };
  try {
    if (c.kind === "cloud" && c.control && c.cluster) {
      const t = await within(CHECK_MS, tokenFor({ control: c.control, dataPlane: c.cluster }));
      address = t.address?.replace(/\/$/, "") || address;
      headers.authorization = `Bearer ${t.token}`;
    } else if (c.id !== "local") {
      // Read again: another app on this computer may have signed in or out.
      const t = await within(CHECK_MS, deviceToken(address, true));
      if (t) headers.authorization = `Bearer ${t}`;
    }
    if (!address) return { state: "down", detail: "It has no address yet" };
    const r = await within(CHECK_MS, fetch(`${address}/v1/health`, { headers }));
    if (r.status === 401) return { state: "signed_out", needsCode: needsCode(await errorCode(r)) };
    const asleep = r.headers.get(ASLEEP_HEADER)?.trim().toLowerCase();
    if (r.status === 503 && asleep && asleep !== "0" && asleep !== "false") return { state: "asleep" };
    const h = r.ok ? await r.json().catch(() => null) as { version?: string; build?: string; api_version?: number; api_min?: number } | null : null;
    if (!h?.version) return { state: "down", detail: r.ok ? "Something other than Quark answered" : `It answered with an error (${r.status})` };
    return { state: "ok", version: h.version, mismatch: apiMismatch(h.api_version, h.api_min, h.version) };
  } catch (e) {
    const msg = String((e as Error)?.message ?? e);
    if (SIGNED_OUT.test(msg)) return { state: "signed_out" };
    // A webview's own words for a refused connection ("Load failed") say nothing.
    return { state: "down", detail: /load failed|failed to fetch|networkerror/i.test(msg) ? "Nothing answered" : msg };
  }
}

/** Forgets a connection and the state kept for it. */
export function forgetConnection(id: string) {
  write(read().filter((x) => x.id !== id));
  share("connections_remove", { id });
  const prefix = scopedKey("", id);
  try {
    for (const k of Object.keys(localStorage)) if (k.startsWith(prefix)) localStorage.removeItem(k);
  } catch { /* storage unavailable */ }
  if (launchChoice() === id) setLaunchChoice(null);
}

/** Moves state written before scopes existed under the current connection, once. */
export function migrateLegacyState() {
  try {
    if (localStorage.getItem(MIGRATED_KEY)) return;
    for (const k of Object.keys(localStorage)) {
      const legacy = LEGACY_KEYS.includes(k) || LEGACY_PREFIXES.some((p) => k.startsWith(p));
      if (!legacy) continue;
      const to = scopedKey(k.slice("quark.".length));
      const v = localStorage.getItem(k);
      if (v != null && localStorage.getItem(to) == null) localStorage.setItem(to, v);
      localStorage.removeItem(k);
    }
    localStorage.setItem(MIGRATED_KEY, "1");
  } catch { /* storage unavailable */ }
}

const ROUTE = "route";

function saveRoute(id: string = connectionId()) {
  // The Connections screen is about every connection, so none of them is left there.
  if (location.hash.startsWith("#/connections")) return;
  try { localStorage.setItem(scopedKey(ROUTE, id), location.hash || "#/"); } catch { /* not remembered */ }
}

/**
 * Starts keeping state per connection: migrates old keys, records the current
 * connection, keeps each connection's last route, and on a switch opens the new
 * connection where it was left (its Projects and workers are not the old one's).
 */
export function initConnections() {
  // The shared list first, so this window's entry is added to it, not over it.
  if (shell()) {
    void syncConnections().then(() => rememberConnection());
    void import("@tauri-apps/api/event")
      .then(({ listen }) => listen("connections-changed", () => { void syncConnections(); }))
      .catch(() => { /* no events: the copy is refreshed at start */ });
  } else {
    rememberConnection();
  }
  const browser = typeof window !== "undefined" && typeof location !== "undefined";
  if (browser) window.addEventListener("hashchange", () => saveRoute());
  onConnectionChange((prev) => {
    if (browser) saveRoute(prev);
    rememberConnection();
    if (!browser || staying) return;
    let next: string | null = null;
    try { next = localStorage.getItem(scopedKey(ROUTE)); } catch { /* none */ }
    const target = next || "#/";
    if (location.hash !== target) location.hash = target;
  });
}

// Before any module reads its scoped state (some read at load).
if (typeof localStorage !== "undefined") migrateLegacyState();
