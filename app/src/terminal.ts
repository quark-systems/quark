// One terminal emulator per daemon terminal (a worker's task id, or a Project id for its
// coordinator), created on first view and kept outside React. Leaving the worker view only
// detaches the host element, so coming back never replays scrollback.
//
// Opening follows quarkd's terminal contract: with the event stream already subscribed, ask
// for a snapshot (an appended `worker.output` event of kind "snapshot"), apply it, then apply
// only that terminal's events with a greater `seq`. A snapshot arriving later (a resync, or a
// repaint after quarkd pruned old output) resizes the emulator and redraws the screen, keeping the
// scrollback the view already has.
//
// A Project's plain shell (the terminal drawer) is different: its output is never in the event
// log. It opens its own WebSocket (`/v1/shells/{id}/stream`), which starts with a repaint, then
// carries output one way and keys and sizes the other.
import { api, ApiError, b64ToBytes, NotAvailable, ShellFrame, shellStreamPath, SigninMovedError, socketTo, Terminal, TerminalOutput, utf8ToB64 } from "./api";
import { getState, onNewSignin, onOutput } from "./store";
import { loadPart } from "./parts";
import { keepScrollback } from "./term/repaint";
import { AdapterOptions, TermAdapter, TERM_FONT, withSpinnerFont } from "./term/types";
import { cssVar } from "./theme";
// Here and not beside the emulator, which loads on demand: a style sheet that failed to load then
// is not asked for again.
import "@xterm/xterm/css/xterm.css";

/** xterm.js DOM renderer on Linux until WebGL is measured on a GPU (ADR-3); WebGL elsewhere. */
export function defaultRenderer(): string {
  const q = new URLSearchParams(location.search).get("renderer");
  if (q) return q;
  return /linux/i.test(navigator.userAgent) && !/android/i.test(navigator.userAgent) ? "dom" : "webgl";
}

/** `none`: the task has no worker window yet (or any more), so no terminal. */
export type TermStatus = "connecting" | "live" | "none" | "unavailable" | "error";

export interface TermHandle {
  id: string;
  host: HTMLDivElement;
  adapter: TermAdapter | null;
  status: TermStatus;
  info: Terminal | null;
  /** Why the terminal is unavailable or failed, for display. */
  error: string | null;
  onStatus: Set<() => void>;
  unsub: (() => void) | null;
  /** Whether keys typed into it reach the agent. Off by default: the worker view's message box is
   * where you write to a worker, and Take over turns this on for a dialog that needs real keys. */
  typing: boolean;
  /** A shell's live stream, open while the terminal is. */
  socket?: WebSocket | null;
}

/** Where a terminal's output comes from: the event log (workers, coordinators) or a shell's own stream. */
export type TermSource = "events" | "shell";

/** How often a shell's lost stream is opened again before the terminal says so. */
const SHELL_TRIES = 5;
const SHELL_RETRY_MS = 1000;

/** How long one step of opening a terminal may take before it says so. */
const STEP_MS = 30_000;

const terms = new Map<string, TermHandle>();

export function getTerm(id: string, source: TermSource = "events"): TermHandle {
  let h = terms.get(id);
  if (h) return h;
  const host = document.createElement("div");
  host.className = "term-host";
  h = { id, host, adapter: null, status: "connecting", info: null, error: null, onStatus: new Set(), unsub: null, typing: source === "shell" };
  terms.set(id, h);
  void (source === "shell" ? openShell(h) : open(h)).catch((e) => openFailed(h, e));
  return h;
}

/** Whatever kept a terminal from opening shows on it, with Retry, instead of "connecting…" for ever. */
function openFailed(h: TermHandle, e: unknown) {
  if (terms.get(h.id) !== h) return; // dropped while opening
  console.warn("terminal failed to open", e);
  h.unsub?.();
  if (e instanceof ApiError && e.status === 404) setStatus(h, "none", "This terminal has ended.");
  else setStatus(h, "error", String((e as Error)?.message ?? e));
}

/** `step`, or an error when it takes too long: a request nothing answers never ends by itself. */
function inTime<T>(step: Promise<T>): Promise<T> {
  let timer: ReturnType<typeof setTimeout>;
  const late = new Promise<never>((_, reject) => {
    const wait = () => {
      timer = setTimeout(() => {
        // While a snapshot is being saved, requests wait for it and then go through.
        if (getState().saving) wait();
        else reject(new Error("Quark took too long to answer."));
      }, STEP_MS);
    };
    wait();
  });
  return Promise.race([step, late]).finally(() => clearTimeout(timer));
}

const loadXterm = () => inTime(loadPart(() => import("./term/xterm"), "createXterm"));

/** Frees an emulator, its renderer and its listeners. */
function dispose(a: TermAdapter | null) {
  (a?.raw() as { dispose?: () => void } | undefined)?.dispose?.();
}

/** A shell: xterm fed by the shell's own stream; keys and sizes go back on it. */
async function openShell(h: TermHandle) {
  const createXterm = await loadXterm();
  // Keys typed while the stream is away (it comes back by itself, below) go out when it is back.
  let unsent: string[] = [];
  let live = false;
  const send = (frame: { type: string; [field: string]: unknown }) => {
    const text = JSON.stringify(frame);
    if (live && h.socket?.readyState === WebSocket.OPEN) h.socket.send(text);
    else if (frame.type === "input") unsent.push(text);
  };
  let resizeTimer = 0;
  const adapter = createXterm({
    cols: 120, rows: 30, fontFamily: withSpinnerFont(cssVar("--font-terminal") || TERM_FONT), fontSize: 13, lineHeight: 1.15,
    renderer: defaultRenderer(),
  }, {
    onData: (d) => { if (h.typing) send({ type: "input", data_b64: utf8ToB64(d) }); },
    onResize: (cols, rows) => {
      clearTimeout(resizeTimer);
      resizeTimer = window.setTimeout(() => send({ type: "resize", cols, rows }), 100);
    },
  });
  await whenAttached(h.host);
  await adapter.open(h.host);
  if (terms.get(h.id) !== h) return dispose(adapter); // dropped while opening
  let ended = false;
  let opened = false;
  let tries = 0;
  // A snapshot of the Cluster cuts the stream for some seconds; the shell itself goes on.
  const again = (why: string) => {
    if (!getState().saving && (!opened || ++tries > SHELL_TRIES)) {
      unsent = [];
      if (!opened) dispose(adapter);
      setStatus(h, "error", why);
      return;
    }
    setStatus(h, "connecting");
    setTimeout(() => { if (terms.get(h.id) === h) void connect(); }, SHELL_RETRY_MS);
  };
  const connect = async () => {
    let socket: WebSocket;
    try {
      const to = await inTime(socketTo(shellStreamPath(h.id)));
      if (terms.get(h.id) !== h) return; // dropped meanwhile
      socket = new WebSocket(to.url, to.protocols);
    } catch (e) {
      again(String((e as Error).message ?? e));
      return;
    }
    h.socket = socket;
    const late = setTimeout(() => {
      if (h.socket !== socket) return;
      h.socket = null;
      socket.close();
      again("Quark took too long to answer.");
    }, STEP_MS);
    socket.onmessage = (m) => {
      let f: ShellFrame;
      try { f = JSON.parse(String(m.data)); } catch { return; }
      clearTimeout(late);
      if (f.type === "snapshot") {
        applyChunk(adapter, { terminal_id: h.id, role: "shell", kind: "snapshot", data_b64: f.data_b64, cols: f.cols, rows: f.rows });
        h.adapter = adapter;
        adapter.setInput(h.typing);
        // Fitting resizes to this view, and onResize tells the shell its new size.
        adapter.fit();
        if (h.typing && !opened) adapter.focus();
        tries = 0;
        opened = live = true;
        unsent.splice(0).forEach((text) => socket.send(text));
        setStatus(h, "live");
      } else if (f.type === "output") {
        adapter.write(b64ToBytes(f.data_b64));
      } else if (f.type === "exited") {
        ended = true;
        setStatus(h, "none", "This shell has ended.");
      }
    };
    socket.onclose = () => {
      clearTimeout(late);
      if (h.socket !== socket || ended || !terms.has(h.id)) return;
      live = false;
      again("The connection to this shell closed.");
    };
  };
  await connect();
}

/** Lets keys through to the agent (Take over), or makes the terminal view only again. */
export function setTyping(h: TermHandle, on: boolean) {
  if (h.typing === on) return;
  h.typing = on;
  h.adapter?.setInput(on);
  if (on) h.adapter?.focus();
  h.onStatus.forEach((f) => f());
}

function setStatus(h: TermHandle, status: TermStatus, error: string | null = null) {
  h.status = status;
  h.error = error;
  h.onStatus.forEach((f) => f());
}

/** Writes one chunk; a snapshot first sizes the emulator to the snapshot and keeps its scrollback. */
export function applyChunk(a: TermAdapter, c: TerminalOutput) {
  const bytes = b64ToBytes(c.data_b64);
  if (c.kind !== "snapshot") return a.write(bytes);
  if (c.cols && c.rows) a.resize(c.cols, c.rows);
  a.write(keepScrollback(bytes));
}

async function open(h: TermHandle) {
  // Buffer chunks (with their seq) until the snapshot says where to start.
  const pending: { chunk: TerminalOutput; seq: number }[] = [];
  let minSeq = -1; // apply only seq > minSeq; -1 until the snapshot is in
  h.unsub = onOutput(h.id, (chunk, seq) => {
    if (!h.adapter || minSeq < 0) pending.push({ chunk, seq });
    else if (seq > minSeq) { applyChunk(h.adapter, chunk); minSeq = seq; }
  }, false);

  let info: Terminal;
  try {
    info = await inTime(api.terminal(h.id));
  } catch (e) {
    if (terms.get(h.id) !== h) return; // dropped meanwhile
    h.unsub?.();
    if (e instanceof NotAvailable) setStatus(h, "unavailable", "Live terminals are not available from this daemon yet");
    else if (e instanceof ApiError && e.code === "unavailable") setStatus(h, "unavailable", "The daemon cannot reach tmux, so live terminals are off");
    else if (e instanceof ApiError && e.status === 404) setStatus(h, "none", "No terminal yet: this task has no worker running.");
    else setStatus(h, "error", String((e as Error).message ?? e));
    return;
  }
  h.info = info;

  const createXterm = await loadXterm();
  const opts: AdapterOptions = {
    cols: info.cols || 120, rows: info.rows || 36, fontFamily: withSpinnerFont(cssVar("--font-terminal") || TERM_FONT), fontSize: 13, lineHeight: 1.15,
    renderer: defaultRenderer(),
  };
  let resizeTimer = 0;
  const adapter = createXterm(opts, {
    onData: (d) => { if (!h.typing) return; api.terminalInput(h.id, d).catch((e) => inputFailed(h, e)); },
    onResize: (cols, rows) => {
      clearTimeout(resizeTimer);
      resizeTimer = window.setTimeout(() => api.terminalResize(h.id, cols, rows).catch(() => {}), 100);
    },
  });
  // xterm measures fonts on open, so wait for the host to be in the document.
  await whenAttached(h.host);
  try {
    await adapter.open(h.host);
    // Without the snapshot the terminal would stay blank until the agent next draws.
    const snap = await inTime(api.terminalSnapshot(h.id));
    applyChunk(adapter, snap.payload);
    minSeq = snap.seq;
  } catch (e) {
    dispose(adapter);
    throw e;
  }
  if (terms.get(h.id) !== h) return dispose(adapter); // dropped while opening
  for (const c of pending.splice(0)) if (c.seq > minSeq) { applyChunk(adapter, c.chunk); minSeq = c.seq; }
  h.adapter = adapter;
  adapter.setInput(h.typing);
  adapter.fit();
  if (h.typing) adapter.focus();
  setStatus(h, "live");
}

/** Keys that did not reach the agent say so on the terminal, instead of looking taken. */
function inputFailed(h: TermHandle, e: unknown) {
  if (e instanceof SigninMovedError) return; // belonged to a previous sign-in
  console.warn("terminal input failed", e);
  if (e instanceof ApiError && e.status === 404) {
    // The terminal is gone: leave Take over, so further keys are not swallowed
    // by the dead route and the typing affordance clears.
    setTyping(h, false);
    setStatus(h, "error", "This terminal has ended, so your keys did not reach the agent.");
  } else setStatus(h, "error", `Your keys did not reach the agent: ${String((e as Error)?.message ?? e)}`);
}

function whenAttached(el: HTMLElement): Promise<void> {
  if (el.isConnected) return Promise.resolve();
  return new Promise((resolve) => {
    const t = setInterval(() => { if (el.isConnected) { clearInterval(t); resolve(); } }, 30);
  });
}

// A new sign-in drops every live terminal on this side, so a remounted view opens
// afresh instead of getting the last sign-in's terminal back from getTerm. A shell
// keeps running where it runs: ending it here would stop work for the next sign-in
// on this window, and a switch of connection would send the end to the new one.
onNewSignin(() => {
  for (const id of [...terms.keys()]) resetTerm(id);
  api.clearInputQueues();
});

/** Drops a terminal so the next view opens it afresh (e.g. after an error). */
export function resetTerm(id: string) {
  const h = terms.get(id);
  if (!h) return;
  terms.delete(id);
  h.unsub?.();
  const socket = h.socket;
  h.socket = null;
  socket?.close();
  h.host.remove();
  dispose(h.adapter);
}

/** A live terminal's text, or null before it is open; for the end-to-end tests. */
export function terminalText(id: string): string | null {
  return terms.get(id)?.adapter?.text() ?? null;
}

export function attach(h: TermHandle, container: HTMLElement) {
  if (h.host.parentElement !== container) container.appendChild(h.host);
  h.adapter?.fit();
}

/** Mounts terminal `id` into `container` with resize tracking and returns handle + unmount cleanup. */
export function mountTerminal(id: string, container: HTMLElement, opts?: { typing?: boolean; source?: TermSource }): { handle: TermHandle; unmount: () => void } {
  const handle = getTerm(id, opts?.source);
  if (opts?.typing !== undefined) setTyping(handle, opts.typing);
  attach(handle, container);
  const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(() => handle.adapter?.fit()) : null;
  ro?.observe(container);
  return {
    handle,
    unmount: () => { ro?.disconnect(); },
  };
}
