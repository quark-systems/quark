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
import { connectionId, connectionKind, daemonUrl, DEFAULT_DAEMON, onConnectionChange, remoteConnection, setDaemonUrl, setRemoteConnection,
  type ConnectionKind } from "./api/client";

export interface Connection {
  id: string;
  kind: ConnectionKind;
  name: string;
  /** The daemon's address (Local, Hosted) or the Cluster's last known address (Cloud). */
  address: string;
  /** Quark Cloud's URL and the Cluster's id, for Cloud. */
  control?: string;
  cluster?: string;
  last_used: string;
  /** What a client last saw of it: signed in, asleep, an error. Shared with QuarkBar. */
  state?: { signed_in?: boolean; asleep?: boolean; last_error?: string | null; updated_at?: string };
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

/** The connection this window shows now. */
export function currentConnection(): Connection {
  const id = connectionId();
  const kind = connectionKind();
  const remote = remoteConnection();
  const address = daemonUrl();
  const name = kind === "cloud" ? (remote?.name ?? remote?.dataPlane ?? "Quark Cluster")
    : kind === "hosted" ? hostName(address)
      : id === "local" ? "This Mac" : hostName(address);
  return {
    id, kind, name, address,
    ...(remote ? { control: remote.control, cluster: remote.dataPlane } : {}),
    last_used: new Date().toISOString(),
  };
}

function hostName(url: string): string {
  try { return new URL(url).host; } catch { return url; }
}

/** This computer's quarkd, for a list that has not recorded it (an app first used signed in to Quark Cloud). */
const LOCAL: Connection = { id: "local", kind: "local", name: "This Mac", address: DEFAULT_DAEMON, last_used: "" };

/**
 * Every connection used from this app, most recent first. In the desktop app this computer
 * is always one of them, so there is always a way back to it.
 */
export function listConnections(): Connection[] {
  const list = read();
  if (shell() && !list.some((c) => c.id === LOCAL.id)) list.push(LOCAL);
  return list.sort((a, b) => b.last_used.localeCompare(a.last_used));
}

/** Records the current connection as used now. */
export function rememberConnection(c: Connection = currentConnection()) {
  const old = read().find((x) => x.id === c.id);
  const next = old?.state && !c.state ? { ...c, state: old.state } : c;
  write([next, ...read().filter((x) => x.id !== c.id)]);
  share("connections_upsert", { connection: next });
}

/** Moves this window to `c`. The caller restarts the event stream (`start()`). */
export function switchTo(c: Connection) {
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

/** Whether the desktop app can open more windows. */
export function canOpenWindows(): boolean { return !!shell(); }

/** Lists every Cluster a Quark Cloud sign-in reaches, so the switcher offers them. */
export function rememberClusters(control: string, clusters: { id: string; name: string; address: string | null }[]) {
  const list = read();
  const base = control.replace(/\/$/, "");
  for (const dp of clusters) {
    const id = `cloud:${base}|${dp.id}`;
    const old = list.find((x) => x.id === id);
    const c: Connection = {
      ...(old ?? { last_used: "" }), id, kind: "cloud", name: dp.name, address: dp.address ?? old?.address ?? "",
      control: base, cluster: dp.id,
    };
    if (old && old.name === c.name && old.address === c.address) continue;
    if (old) Object.assign(old, c); else list.push(c);
    share("connections_upsert", { connection: c });
  }
  write(list);
}

/** Forgets a connection and the state kept for it. */
export function forgetConnection(id: string) {
  write(read().filter((x) => x.id !== id));
  share("connections_remove", { id });
  const prefix = scopedKey("", id);
  try {
    for (const k of Object.keys(localStorage)) if (k.startsWith(prefix)) localStorage.removeItem(k);
  } catch { /* storage unavailable */ }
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
    if (!browser) return;
    let next: string | null = null;
    try { next = localStorage.getItem(scopedKey(ROUTE)); } catch { /* none */ }
    const target = next || "#/";
    if (location.hash !== target) location.hash = target;
  });
}

// Before any module reads its scoped state (some read at load).
if (typeof localStorage !== "undefined") migrateLegacyState();
