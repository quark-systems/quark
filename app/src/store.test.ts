import { afterEach, describe, expect, it, vi } from "vitest";
import {
  AppState, applyEvent, checkStream, effectiveCapabilities, getState, handleEvent, initialState,
  closePullRequest, isPaused, loadAccounts, loadChat, loadFullTranscript, loadPullRequests, loadSideChats, loadTranscript, markAsleep, mergePullRequest, NOTICES_KEPT, onNewSignin, onOutput, registerOpenLoad, resumeWorkspace, start, STREAM_CHECK_MS, STREAM_GRACE_MS, STREAM_WAIT_MS,
  taskOf,
} from "./store";
import { api, ASLEEP_HEADER, DEFAULT_DAEMON, type DaemonEvent, type Health, SAVING_HEADER, setDaemonUrl, type Task, WAKE_HEADER } from "./api";
import { liveStatus } from "./shell/connectionStatus";
import { checkWebSession, resetWebSessionForTests, setUnknownWebSessionHandler } from "./webSession";

const task = (over: Partial<Task> = {}): Task => ({
  id: "t1", project_id: "p1", title: "Fix the parser", state: "queued",
  created_at: "2026-10-02T10:00:00Z", updated_at: "2026-10-02T10:00:00Z", ...over,
});
const ev = (seq: number, type: string, payload: unknown, project_id: string | null = "p1"): DaemonEvent =>
  ({ seq, type, payload, project_id, ts: "2026-10-02T10:00:00Z" });

describe("applyEvent", () => {
  it("keeps the review loop's reviewers off the list of workers", () => {
    let s = applyEvent(initialState, ev(1, "task.created", task({ id: "r1", kind: "review" })));
    s = applyEvent(s, ev(2, "task.state_changed", { task: task({ id: "r1", kind: "review", state: "done" }), previous_state: "running" }));
    expect(s.tasks).toEqual({});
    expect(taskOf(s, "r1")?.state).toBe("done");
  });

  it("merges an account's new quota and ignores accounts not loaded yet", () => {
    const quota = { state: "known" as const, remaining_percent: 40, windows: [], plan: "max", detail: null, checked_at: null };
    const account = {
      id: "acc_2", harness: "claude-code", label: "Work", config_dir: "/a/work", default: false, pools: ["max"],
      health: { state: "configured" as const, detail: "found" }, quota: { ...quota, state: "pending" as const, remaining_percent: null },
      active_tasks: 0, launchable: true,
    };
    const loaded: AppState = { ...initialState, accounts: { acc_2: account }, accountOrder: ["acc_2"], accountsAvailable: true };
    const s = applyEvent(loaded, ev(1, "account.quota_changed", { account_id: "acc_2", harness: "claude-code", quota }, null));
    expect(s.accounts.acc_2.quota.remaining_percent).toBe(40);
    expect(s.accounts.acc_2.label).toBe("Work");
    const other = ev(2, "account.quota_changed", { account_id: "acc_9", harness: "codex", quota }, null);
    expect(applyEvent(s, other)).toBe(s);
  });

  it("upserts tasks from created and state_changed events", () => {
    let s = applyEvent(initialState, ev(1, "task.created", task()));
    s = applyEvent(s, ev(2, "task.state_changed", {
      task: task({ state: "running", state_note: "started" }), previous_state: "queued",
    }));
    expect(s.tasks.t1.state).toBe("running");
    expect(s.tasks.t1.state_note).toBe("started");
    expect(Object.keys(s.tasks)).toEqual(["t1"]);
  });

  it("drops a worker once it is cleared", () => {
    let s = applyEvent(initialState, ev(1, "task.created", task({ state: "failed" })));
    s = applyEvent(s, ev(2, "task.state_changed", {
      task: task({ state: "failed", cleared_at: "2026-10-22T20:00:00Z" }), previous_state: "failed",
    }));
    expect(s.tasks).toEqual({});
    expect(applyEvent(s, ev(3, "task.state_changed", { task: task({ cleared_at: "x" }), previous_state: "failed" }))).toBe(s);
  });

  it("is idempotent when an event is replayed", () => {
    const e = ev(1, "task.created", task());
    const once = applyEvent(initialState, e);
    expect(applyEvent(once, e).tasks).toEqual(once.tasks);
  });

  it("merges partial project updates", () => {
    let s = applyEvent(initialState, ev(1, "project.updated", { id: "p1", name: "P", created_at: "", updated_at: "" }));
    s = applyEvent(s, ev(2, "project.updated", { id: "p1", status: "ready" }));
    expect(s.projects.p1.name).toBe("P");
    expect(s.projects.p1.status).toBe("ready");
  });

  it("forgets a deleted project with its workers and decisions", () => {
    let s = applyEvent(initialState, ev(1, "project.updated", { id: "p1", name: "P", created_at: "", updated_at: "" }));
    s = applyEvent(s, ev(2, "project.updated", { id: "p2", name: "Q", created_at: "", updated_at: "" }));
    s = applyEvent(s, ev(3, "task.created", { id: "t1", project_id: "p1", title: "a", state: "running", created_at: "", updated_at: "" }));
    s = applyEvent(s, ev(4, "task.created", { id: "t2", project_id: "p2", title: "b", state: "running", created_at: "", updated_at: "" }));
    s = applyEvent(s, ev(5, "decision.opened", { id: "d1", project_id: "p1", question: "?", state: "open", opened_at: "" }));
    s = applyEvent(s, ev(6, "project.deleted", { id: "p1", name: "P" }));
    expect(Object.keys(s.projects)).toEqual(["p2"]);
    expect(Object.keys(s.tasks)).toEqual(["t2"]);
    expect(s.decisions).toEqual({});
    expect(applyEvent(s, ev(7, "project.deleted", { id: "p1", name: "P" }))).toBe(s);
  });

  const entry = { role: "assistant", text: "working", is_error: false, truncated: false, ts: null };

  it("appends coordinator entries only to a loaded chat, keyed by the event seq", () => {
    expect(applyEvent(initialState, ev(7, "coordinator.message", { coordinator_id: "p1", entry })).chat).toEqual({});
    let s: AppState = { ...initialState, chat: { p1: [] } };
    s = applyEvent(s, ev(7, "coordinator.message", { coordinator_id: "p1", entry }));
    s = applyEvent(s, ev(7, "coordinator.message", { coordinator_id: "p1", entry }));
    expect(s.chat.p1).toEqual([{ ...entry, id: 7 }]);
  });

  it("keeps the sent message's id on its entry, and tracks the outbox of a loaded chat", () => {
    let s: AppState = { ...initialState, chat: { p1: [] }, outbox: { p1: {} } };
    s = applyEvent(s, ev(8, "coordinator.message", { coordinator_id: "p1", entry: { ...entry, role: "user" }, message_id: "msg_1" }));
    expect(s.chat.p1[0].message_id).toBe("msg_1");
    const m = { id: "msg_2", coordinator_id: "p1", text: "and lint", state: "queued", created_at: "t", updated_at: "t" };
    s = applyEvent(s, ev(9, "coordinator.outbox", m));
    expect(s.outbox.p1.msg_2.state).toBe("queued");
    s = applyEvent(s, ev(10, "coordinator.outbox", { ...m, state: "cancelled" }));
    expect(s.outbox.p1.msg_2.state).toBe("cancelled");
    expect(applyEvent(initialState, ev(9, "coordinator.outbox", m)).outbox).toEqual({});
  });

  it("appends worker transcript entries to a loaded transcript", () => {
    expect(applyEvent(initialState, ev(3, "worker.transcript", { task_id: "t1", entry })).transcripts).toEqual({});
    const s = applyEvent({ ...initialState, transcripts: { t1: [] } }, ev(3, "worker.transcript", { task_id: "t1", entry }));
    expect(s.transcripts.t1).toEqual([{ ...entry, id: 3 }]);
  });

  it("counts task events so views can refetch", () => {
    let s = applyEvent(initialState, ev(1, "task.event", { id: 1, task_id: "t1", kind: "note", note: "", ts: "" }));
    s = applyEvent(s, ev(2, "task.event", { id: 2, task_id: "t1", kind: "note", note: "", ts: "" }));
    expect(s.taskActivity.t1).toBe(2);
  });

  it("appends dispatch records to a task's loaded records", () => {
    const rec = { id: "dsp_1", task_id: "t1", decided_by: "coordinator", recorded_at: "2026-10-02T10:00:00Z" };
    // Not loaded yet: the later fetch includes it.
    expect(applyEvent(initialState, ev(1, "dispatch.recorded", rec))).toBe(initialState);
    let s = applyEvent({ ...initialState, dispatch: { t1: [] } }, ev(1, "dispatch.recorded", rec));
    s = applyEvent(s, ev(2, "dispatch.recorded", rec));
    expect(s.dispatch.t1).toEqual([rec]);
  });

  it("leaves state untouched for events it does not render", () => {
    expect(applyEvent(initialState, ev(1, "some.future_event", {}))).toBe(initialState);
  });
});

describe("decisions", () => {
  const open = { id: "d1", project_id: "p1", question: "Keep history?", state: "open", opened_at: "2026-10-02T10:00:00Z" };
  it("replaces a decision when it is answered", () => {
    let s = applyEvent(initialState, ev(1, "decision.opened", open));
    s = applyEvent(s, ev(2, "decision.answered", { ...open, state: "answered", answer: "Latest only", answered_by: "matt", answered_at: "2026-10-02T10:05:00Z" }));
    expect(s.decisions.d1).toMatchObject({ state: "answered", answer: "Latest only", answered_by: "matt" });
  });
});

describe("memory proposals", () => {
  const proposed = { id: "m1", project_id: "p1", text: "Keep it small.", evidence: { files: [] }, source: "worker", state: "proposed", proposed_at: "2026-10-02T10:00:00Z" };
  it("replaces a proposal when it is decided", () => {
    let s = applyEvent(initialState, ev(1, "memory.proposed", proposed));
    expect(s.memoryProposals.m1.state).toBe("proposed");
    s = applyEvent(s, ev(2, "memory.accepted", { ...proposed, state: "accepted", text: "Keep it small, always.", decided_by: "matt" }));
    expect(s.memoryProposals.m1).toMatchObject({ state: "accepted", text: "Keep it small, always.", decided_by: "matt" });
    s = applyEvent(s, ev(3, "memory.rejected", { ...proposed, id: "m2", state: "rejected" }));
    expect(Object.keys(s.memoryProposals)).toEqual(["m1", "m2"]);
  });
});

describe("beads", () => {
  it("keeps each Project's Beads status and counts its changes", () => {
    let s = applyEvent(initialState, ev(1, "beads.status", { project_id: "p1", state: "setting_up", detail: "Creating the database" }));
    s = applyEvent(s, ev(2, "beads.status", { project_id: "p1", state: "ready", sync_rules: [] }));
    expect(s.beads.p1).toMatchObject({ state: "ready", sync_rules: [] });
    s = applyEvent(s, ev(3, "beads.changed", { project_id: "p1", issue_id: "qk-1", op: "update" }));
    s = applyEvent(s, ev(4, "beads.changed", { project_id: "p1", op: "sync" }));
    expect(s.beadsActivity.p1).toBe(2);
  });

  it("keeps the newest version of a New issue draft", () => {
    const draft = { id: "idr-1", project_id: "p1", state: "open", messages: [], issues: [], related: [], waiting: true, created: {},
      created_at: "2026-10-02T10:00:00Z", updated_at: "2026-10-02T10:00:01Z" };
    let s = applyEvent(initialState, ev(1, "issue_draft.updated", draft));
    s = applyEvent(s, ev(2, "issue_draft.updated", { ...draft, waiting: false, updated_at: "2026-10-02T10:00:03Z" }));
    expect(s.issueDrafts["idr-1"].waiting).toBe(false);
    // An older version arriving late changes nothing.
    expect(applyEvent(s, ev(3, "issue_draft.updated", { ...draft, updated_at: "2026-10-02T10:00:02Z" }))).toBe(s);
  });

  it("keeps the latest notices once each", () => {
    const n = { project_id: "p1", kind: "now", text: "t1: done" };
    let s = applyEvent(initialState, ev(1, "notice.posted", n));
    expect(applyEvent(s, ev(1, "notice.posted", n))).toBe(s);
    expect(s.notices).toMatchObject([{ seq: 1, text: "t1: done" }]);
    for (let i = 2; i < NOTICES_KEPT + 5; i++) s = applyEvent(s, ev(i, "notice.posted", n));
    expect(s.notices).toHaveLength(NOTICES_KEPT);
    expect(s.notices[s.notices.length - 1].seq).toBe(NOTICES_KEPT + 4);
  });
});

/** The event socket opens once its URL resolves (a data plane token when remote), a few microtasks after start(). */
async function socketOpened() {
  for (let i = 0; i < 5; i++) await Promise.resolve();
}

describe("capabilities, session pause, wake, and instance_id", () => {
  class FakeWebSocket {
    static instances: FakeWebSocket[] = [];
    url: string;
    closed = false;
    onopen: (() => void) | null = null;
    onmessage: ((ev: { data: string }) => void) | null = null;
    onclose: (() => void) | null = null;
    onerror: (() => void) | null = null;
    constructor(url: string) {
      this.url = url;
      FakeWebSocket.instances.push(this);
    }
    close() { this.closed = true; }
    emitOpen() { this.onopen?.(); }
    emitClose() { this.onclose?.(); }
  }

  function stubDaemon(routes: (url: string, init?: RequestInit) => Response | Promise<Response>) {
    FakeWebSocket.instances = [];
    vi.stubGlobal("WebSocket", FakeWebSocket);
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const path = String(input).replace(/^https?:\/\/[^/]+/, "");
      return routes(path, init);
    }));
  }

  function jsonResponse(body: unknown, status = 200, headers: Record<string, string> = {}) {
    return new Response(JSON.stringify(body), {
      status,
      headers: { "content-type": "application/json", ...headers },
    });
  }

  afterEach(() => {
    resetWebSessionForTests();
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("does not check the sign-in from the interval tick, only from an occasion", async () => {
    vi.stubGlobal("document", { querySelector: (sel: string) => (sel === 'meta[name="quark-hosted"]' ? {} : null), visibilityState: "visible" });
    const sessionFetch = vi.fn(async () => new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-a" }), { status: 200 }));
    vi.stubGlobal("fetch", vi.fn(async (input: unknown) => {
      if (String(input).includes("/v1/auth/web/session")) return sessionFetch();
      return new Response("[]", { status: 200, headers: { "content-type": "application/json" } });
    }));
    // Interval ticks pass sessionCheck: false, so a minute of idle checks nothing.
    await checkStream({ sessionCheck: false });
    await checkStream({ sessionCheck: false });
    await checkStream({ sessionCheck: false });
    expect(sessionFetch).not.toHaveBeenCalled();
    // One occasion (focus/visibility) checks once.
    await checkStream();
    expect(sessionFetch).toHaveBeenCalledTimes(1);
  });

  it("through start(), a minute idle makes no session request beyond the start's two", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("document", { querySelector: (sel: string) => (sel === 'meta[name="quark-hosted"]' ? {} : null), visibilityState: "visible", addEventListener: vi.fn() });
    vi.stubGlobal("window", { addEventListener: vi.fn() });
    const sessionFetch = vi.fn(async () => new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-a" }), { status: 200 }));
    stubDaemon((path) => {
      if (path === "/v1/auth/web/session") return sessionFetch();
      if (path === "/v1/health") return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: 0, instance_id: "inst-1" });
      return jsonResponse([]);
    });
    await start();
    for (let i = 0; FakeWebSocket.instances.length === 0 && i < 50; i++) await Promise.resolve();
    expect(FakeWebSocket.instances).toHaveLength(1);
    FakeWebSocket.instances[0].emitOpen();
    // One start checks twice: before the first health ask, and before the stream.
    expect(sessionFetch).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sessionFetch).toHaveBeenCalledTimes(2);
  });

  it("defaults capabilities to enabled when absent and honors explicit flags", () => {
    expect(effectiveCapabilities(null, "local")).toEqual({
      keychain: true, sandbox: true, updates: true, hosts: true, import: true, editor_url_template: null,
      shells: true, local_paths: true, secrets: "keychain",
    });
    const h: Health = {
      status: "ok", version: "0.4.1", engine: "native", last_seq: 1,
      capabilities: { keychain: false, sandbox: false, updates: false, hosts: false, import: false, editor_url_template: "/code/?folder={path}" },
    };
    expect(effectiveCapabilities(h, "local")).toEqual({
      keychain: false, sandbox: false, updates: false, hosts: false, import: false, editor_url_template: "/code/?folder={path}",
      shells: true, local_paths: true, secrets: "none",
    });
  });

  it("reads a Cluster core's own capabilities and offers local paths only on a Local connection", () => {
    const core: Health = {
      status: "ok", version: "0.4.1", engine: "native", last_seq: 1,
      capabilities: { keychain: true, sandbox: true, updates: false, hosts: true, import: false, shells: false, local_paths: false, secrets: "managed" },
    };
    const c = effectiveCapabilities(core, "cloud");
    expect(c.shells).toBe(false);
    expect(c.local_paths).toBe(false);
    expect(c.secrets).toBe("managed");
    // An older core that does not say: still no local paths on a Cloud connection.
    expect(effectiveCapabilities({ ...core, capabilities: undefined }, "cloud").local_paths).toBe(false);
    expect(effectiveCapabilities({ ...core, hosted: true, capabilities: undefined }, "local").local_paths).toBe(false);
  });

  it("sets authExpired on 401 and stops WebSocket reconnects", async () => {
    vi.useFakeTimers();
    stubDaemon((path) => {
      if (path === "/v1/health") return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: 5, instance_id: "inst-1" });
      if (path === "/v1/projects/p1") return jsonResponse({ error: { message: "unauthorized" } }, 401);
      return jsonResponse([]);
    });

    await start();
    await socketOpened();
    expect(FakeWebSocket.instances).toHaveLength(1);
    const sock = FakeWebSocket.instances[0];
    sock.emitOpen();
    expect(getState().connected).toBe(true);

    await expect(api.project("p1")).rejects.toThrow(/401/);
    expect(getState().authExpired).toBe(true);
    expect(getState().connected).toBe(false);
    expect(isPaused()).toBe(true);
    expect(sock.closed).toBe(true);

    await vi.advanceTimersByTimeAsync(10_000);
    expect(FakeWebSocket.instances).toHaveLength(1);
  });

  it("raises authEpoch once for a sign-in that ends, and again when start() begins one", async () => {
    stubDaemon((path) => {
      if (path === "/v1/health") return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: 5, instance_id: "inst-1" });
      if (path === "/v1/projects/p1") return jsonResponse({ error: { message: "unauthorized" } }, 401);
      return jsonResponse([]);
    });

    await start();
    const epoch = getState().authEpoch;
    await expect(api.project("p1")).rejects.toThrow(/401/);
    await expect(api.project("p1")).rejects.toThrow(/401/);
    expect(getState().authExpired).toBe(true);
    expect(getState().authEpoch).toBe(epoch + 1);
    await start();
    expect(getState().authEpoch).toBe(epoch + 2);
  });

  it("raises signinEpoch for a new sign-in, not for a same-signin start, and always after a sign-in ended", async () => {
    stubDaemon((path) => {
      if (path === "/v1/health") return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: 5, instance_id: "inst-1" });
      if (path === "/v1/projects/p1") return jsonResponse({ error: { message: "unauthorized" } }, 401);
      return jsonResponse([]);
    });
    let cleared = 0;
    const off = onNewSignin(() => { cleared++; });
    try {
      await start();
      const epoch = getState().signinEpoch;
      await start({ sameSignin: true });
      expect(getState().signinEpoch).toBe(epoch);
      expect(cleared).toBe(1); // only the first start, a new sign-in
      await start();
      expect(getState().signinEpoch).toBe(epoch + 1);
      expect(cleared).toBe(2);
      await expect(api.project("p1")).rejects.toThrow(/401/);
      expect(getState().authExpired).toBe(true);
      await start({ sameSignin: true });
      expect(getState().signinEpoch).toBe(epoch + 2);
      expect(cleared).toBe(3);
    } finally { off(); }
  });

  it("a late first id during start's own check starts exactly one more time, and the old start sends nothing more", async () => {
    vi.stubGlobal("document", { querySelector: (sel: string) => (sel === 'meta[name="quark-hosted"]' ? {} : null), visibilityState: "visible", addEventListener: vi.fn() });
    setUnknownWebSessionHandler(() => { void start(); });
    let sessionCalls = 0;
    let healthCalls = 0;
    stubDaemon((path) => {
      if (path === "/v1/auth/web/session") {
        sessionCalls++;
        return sessionCalls === 1 ? jsonResponse({ error: "unavailable" }, 503) : jsonResponse({ access_token: "tok", expires_in: 900, session: "s-a" });
      }
      if (path === "/v1/health") { healthCalls++; return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: 5, instance_id: "inst-1" }); }
      return jsonResponse([]);
    });
    await checkWebSession(); // the load check fails; the page goes on without an id
    const epoch = getState().signinEpoch;
    await start();
    await vi.waitFor(() => expect(getState().signinEpoch).toBe(epoch + 2));
    await vi.waitFor(() => expect(FakeWebSocket.instances).toHaveLength(1));
    expect(healthCalls).toBe(1); // the old start never asked for health
    expect(sessionCalls).toBe(4); // load, old start, fresh start, its stream check
  });

  it("a late first id during connect's check starts exactly one more time, and the old connect opens no stream", async () => {
    vi.stubGlobal("document", { querySelector: (sel: string) => (sel === 'meta[name="quark-hosted"]' ? {} : null), visibilityState: "visible", addEventListener: vi.fn() });
    setUnknownWebSessionHandler(() => { void start(); });
    let sessionCalls = 0;
    let healthCalls = 0;
    stubDaemon((path) => {
      if (path === "/v1/auth/web/session") {
        sessionCalls++;
        return sessionCalls <= 2 ? jsonResponse({ error: "unavailable" }, 503) : jsonResponse({ access_token: "tok", expires_in: 900, session: "s-a" });
      }
      if (path === "/v1/health") { healthCalls++; return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: 5, instance_id: "inst-1" }); }
      return jsonResponse([]);
    });
    await checkWebSession();
    const epoch = getState().signinEpoch;
    await start();
    await vi.waitFor(() => expect(getState().signinEpoch).toBe(epoch + 2));
    await vi.waitFor(() => expect(FakeWebSocket.instances).toHaveLength(1));
    expect(healthCalls).toBe(2); // the old start's health, then the fresh start's
    expect(sessionCalls).toBe(5); // load, old start, old connect, fresh start, its stream check
  });

  it("says a snapshot is being saved, and is back from the last event when it is over", async () => {
    vi.useFakeTimers();
    let saving = false;
    stubDaemon((path) => {
      if (saving) return jsonResponse({ error: { code: "saving", message: "saving" } }, 503, { [SAVING_HEADER]: "1" });
      if (path === "/v1/health") return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: 10, instance_id: "inst-1" });
      return jsonResponse([]);
    });
    await start();
    await socketOpened();
    FakeWebSocket.instances[0].emitOpen();
    saving = true;
    FakeWebSocket.instances[0].emitClose();
    await vi.advanceTimersByTimeAsync(20_000);
    expect(getState()).toMatchObject({ saving: true, connected: false, asleep: false });
    expect(liveStatus(getState(), 1).word).toBe("Saving a snapshot…");

    saving = false;
    await vi.advanceTimersByTimeAsync(2_500);
    await socketOpened();
    expect(FakeWebSocket.instances).toHaveLength(2);
    FakeWebSocket.instances[1].emitOpen();
    expect(getState()).toMatchObject({ saving: false, connected: true });
  });

  it("pauses on 503 with ASLEEP_HEADER, stops reconnects, and wakes with X-Quark-Wake", async () => {
    vi.useFakeTimers();
    let asleep = false;
    let wakeSeen = false;
    let head = 10;
    stubDaemon((path, init) => {
      if (path === "/v1/health") {
        if (new Headers(init?.headers).get(WAKE_HEADER) === "1") {
          wakeSeen = true;
          asleep = false;
        }
        if (asleep) return jsonResponse({ error: { message: "asleep" } }, 503, { [ASLEEP_HEADER]: "1" });
        return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: head, instance_id: "inst-1" });
      }
      if (path.startsWith("/v1/projects?include_archived=true")) {
        return jsonResponse([{ id: "p1", name: "Proj 1", created_at: "t", updated_at: "t" }]);
      }
      return jsonResponse([]);
    });

    await start();
    await socketOpened();
    const sock1 = FakeWebSocket.instances[0];
    sock1.emitOpen();
    handleEvent(ev(12, "project.updated", { id: "p1", name: "Proj 1", created_at: "t", updated_at: "t" }));
    expect(getState().lastSeq).toBe(12);
    head = 12;

    // Workspace goes asleep and WebSocket closes.
    asleep = true;
    sock1.emitClose();
    await vi.runAllTicks();
    await socketOpened();

    expect(getState().asleep).toBe(true);
    expect(getState().connected).toBe(false);
    expect(isPaused()).toBe(true);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(FakeWebSocket.instances).toHaveLength(1);

    // Resuming sends X-Quark-Wake: 1 and reconnects from lastSeq (12).
    await resumeWorkspace();
    await socketOpened();
    expect(wakeSeen).toBe(true);
    expect(getState().asleep).toBe(false);
    expect(FakeWebSocket.instances).toHaveLength(2);
    expect(FakeWebSocket.instances[1].url).toMatch(/\/v1\/events\?cursor=12$/);
  });

  it("keeps asking while the gateway is still waking the workspace", async () => {
    vi.useFakeTimers();
    let asleep = false;
    let wakeAsks = 0;
    stubDaemon((path, init) => {
      if (path === "/v1/health") {
        if (new Headers(init?.headers).get(WAKE_HEADER) === "1") {
          wakeAsks++;
          // The first two asks start and wait on the resume: 503 without the asleep header.
          if (wakeAsks <= 2) return jsonResponse({ error: { code: "waking", message: "Quark is waking up." } }, 503);
          asleep = false;
        }
        if (asleep) return jsonResponse({ error: { message: "asleep" } }, 503, { [ASLEEP_HEADER]: "1" });
        return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: 10, instance_id: "inst-1" });
      }
      return jsonResponse([]);
    });
    await start();
    await socketOpened();
    FakeWebSocket.instances[0].emitOpen();
    asleep = true;
    FakeWebSocket.instances[0].emitClose();
    await vi.runAllTicks();
    await socketOpened();
    expect(getState().asleep).toBe(true);

    const resumed = resumeWorkspace();
    await vi.advanceTimersByTimeAsync(5_000);
    await resumed;
    await socketOpened();
    expect(wakeAsks).toBe(3);
    expect(getState().asleep).toBe(false);
  });

  it("resets store state and runs fresh start() when health.instance_id changes", async () => {
    vi.useFakeTimers();
    let instanceId = "inst-1";
    stubDaemon((path) => {
      if (path === "/v1/health") {
        return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: instanceId === "inst-1" ? 5 : 1, instance_id: instanceId });
      }
      if (path.startsWith("/v1/projects?include_archived=true")) {
        return jsonResponse([{
          id: instanceId === "inst-1" ? "p1" : "p2",
          name: instanceId === "inst-1" ? "Old Project" : "New Project",
          created_at: "t", updated_at: "t",
        }]);
      }
      return jsonResponse([]);
    });

    await start();
    await socketOpened();
    expect(Object.keys(getState().projects)).toEqual(["p1"]);
    expect(getState().instanceId).toBe("inst-1");
    FakeWebSocket.instances[0].emitOpen();
    handleEvent(ev(7, "task.created", task({ id: "t-old", project_id: "p1" })));
    expect(getState().tasks["t-old"]).toBeDefined();

    // Workspace behind origin switches to another instance.
    instanceId = "inst-2";
    FakeWebSocket.instances[0].emitClose();
    await vi.advanceTimersByTimeAsync(0);
    await Promise.resolve();
    await Promise.resolve();
    await vi.advanceTimersByTimeAsync(0);

    expect(getState().instanceId).toBe("inst-2");
    expect(Object.keys(getState().projects)).toEqual(["p2"]);
    expect(getState().tasks).toEqual({});
    expect(getState().lastSeq).toBe(1);
    expect(FakeWebSocket.instances[FakeWebSocket.instances.length - 1].url).toMatch(/\/v1\/events\?cursor=1$/);
  });

  const entry = (id: number, text: string) => ({ id, role: "assistant", text, is_error: false, truncated: false, ts: null });
  const projectStub = (restored: () => boolean, extra?: (path: string) => Response | Promise<Response> | undefined) => (path: string) => {
    if (path === "/v1/health") return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: restored() ? 9 : 5, instance_id: "inst-1" });
    if (path.startsWith("/v1/projects?include_archived=true")) return jsonResponse([{ id: "p1", name: "Proj 1", created_at: "t", updated_at: "t" }]);
    if (path === "/v1/projects/p1/tasks") return jsonResponse([{ id: "t1", project_id: "p1", title: "Fix it", state: "running", created_at: "t", updated_at: "t" }]);
    const r = extra?.(path);
    if (r) return r;
    return jsonResponse([]);
  };

  it("reloads an open chat when starting over after a restore, so an event past the cursor is not lost", async () => {
    vi.useFakeTimers();
    let restored = false;
    stubDaemon(projectStub(() => restored, (path) =>
      path === "/v1/coordinators/p1/messages?limit=1000"
        ? jsonResponse(restored ? [entry(6, "before"), entry(10, "echo after-the-restore")] : [entry(6, "before")]) : undefined));
    const unregister = registerOpenLoad("chat:p1", () => loadChat("p1"), (s) => "p1" in s.projects);
    try {
      await start();
      await socketOpened();
      FakeWebSocket.instances[0].emitOpen();
      await loadChat("p1");
      handleEvent(ev(12, "notice.posted", { project_id: "p1", kind: "now", text: "n12" }));
      expect(getState().lastSeq).toBe(12);

      // The Cluster goes back: the stream closes and its head is behind what was seen.
      restored = true;
      FakeWebSocket.instances[0].emitClose();
      await vi.advanceTimersByTimeAsync(1_000);
      await socketOpened();

      expect(FakeWebSocket.instances).toHaveLength(2);
      expect(FakeWebSocket.instances[1].url).toMatch(/\/v1\/events\?cursor=9$/);
      expect(getState().chat["p1"].map((m) => m.text)).toContain("echo after-the-restore");
      expect(getState().error).toBeNull();
    } finally { unregister(); }
  });

  it("reloads an open transcript when starting over after a restore", async () => {
    vi.useFakeTimers();
    let restored = false;
    stubDaemon(projectStub(() => restored, (path) =>
      path === "/v1/tasks/t1/transcript?limit=1000"
        ? jsonResponse(restored ? [entry(6, "before"), entry(10, "after the restore")] : [entry(6, "before")]) : undefined));
    const unregister = registerOpenLoad("transcript:t1", () => loadTranscript("t1"), (s) => "t1" in s.tasks);
    try {
      await start();
      await socketOpened();
      FakeWebSocket.instances[0].emitOpen();
      await loadTranscript("t1");
      handleEvent(ev(12, "notice.posted", { project_id: "p1", kind: "now", text: "n12" }));
      restored = true;
      FakeWebSocket.instances[0].emitClose();
      await vi.advanceTimersByTimeAsync(1_000);
      await socketOpened();
      expect(FakeWebSocket.instances[1].url).toMatch(/\/v1\/events\?cursor=9$/);
      expect(getState().transcripts["t1"].map((m) => m.text)).toContain("after the restore");
    } finally { unregister(); }
  });

  it("reloads a cleared worker's whole transcript after a restore, though the snapshot lists no such task", async () => {
    vi.useFakeTimers();
    let restored = false;
    stubDaemon((path) => {
      if (path === "/v1/health") return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: restored ? 9 : 5, instance_id: "inst-1" });
      if (path.startsWith("/v1/projects?include_archived=true")) return jsonResponse([{ id: "p1", name: "Proj 1", created_at: "t", updated_at: "t" }]);
      if (path.startsWith("/v1/tasks/t9/transcript?after=0")) return jsonResponse(restored ? [entry(10, "after the restore")] : [entry(6, "before")]);
      if (path.startsWith("/v1/tasks/t9/transcript?after=")) return jsonResponse([]);
      return jsonResponse([]);
    });
    const unregister = registerOpenLoad("transcript:t9", () => loadFullTranscript("t9"), () => true);
    try {
      await start();
      await socketOpened();
      FakeWebSocket.instances[0].emitOpen();
      await loadFullTranscript("t9");
      handleEvent(ev(12, "notice.posted", { project_id: "p1", kind: "now", text: "n12" }));
      restored = true;
      FakeWebSocket.instances[0].emitClose();
      await vi.advanceTimersByTimeAsync(1_000);
      await socketOpened();
      expect(getState().transcripts["t9"].map((m) => m.text)).toContain("after the restore");
    } finally { unregister(); }
  });

  it("asks for nothing of the old connection when start() runs for another one, and shows no error", async () => {
    vi.useFakeTimers();
    let messagesCalls = 0;
    stubDaemon(projectStub(() => false, (path) => {
      if (path === "/v1/coordinators/p1/messages?limit=1000") { messagesCalls++; return jsonResponse([entry(6, "before")]); }
      return undefined;
    }));
    const unregister = registerOpenLoad("chat:p1", () => loadChat("p1"), (s) => "p1" in s.projects);
    try {
      await start();
      await socketOpened();
      FakeWebSocket.instances[0].emitOpen();
      await loadChat("p1");
      const before = messagesCalls;
      expect(before).toBeGreaterThan(0);
      setDaemonUrl("http://127.0.0.1:9999");
      await start();
      await socketOpened();
      expect(messagesCalls).toBe(before);
      expect(FakeWebSocket.instances).toHaveLength(2);
      expect(getState().error).toBeNull();
    } finally { unregister(); setDaemonUrl(DEFAULT_DAEMON); }
  });

  it("still brings the conversation back when health fails once after a restore and then answers", async () => {
    vi.useFakeTimers();
    let healthFails = false;
    stubDaemon((path) => {
      if (path === "/v1/health") {
        if (healthFails) return jsonResponse({ error: { message: "down" } }, 503);
        return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: 9, instance_id: "inst-1" });
      }
      if (path.startsWith("/v1/projects?include_archived=true")) return jsonResponse([{ id: "p1", name: "Proj 1", created_at: "t", updated_at: "t" }]);
      if (path === "/v1/coordinators/p1/messages?limit=1000") return jsonResponse([entry(10, "echo after-the-restore")]);
      return jsonResponse([]);
    });
    const unregister = registerOpenLoad("chat:p1", () => loadChat("p1"), (s) => "p1" in s.projects);
    try {
      await start();
      await socketOpened();
      FakeWebSocket.instances[0].emitOpen();
      await loadChat("p1");
      healthFails = true;
      await start(); // resets, then health does not answer: nothing is remembered from the state
      expect(FakeWebSocket.instances).toHaveLength(1);
      healthFails = false;
      await start();
      await socketOpened();
      expect(FakeWebSocket.instances).toHaveLength(2);
      expect(getState().chat["p1"].map((m) => m.text)).toContain("echo after-the-restore");
    } finally { unregister(); }
  });

  it("connects the stream even when a registered load never answers", async () => {
    vi.useFakeTimers();
    stubDaemon(projectStub(() => false));
    let unregister: () => void = () => {};
    try {
      await start();
      await socketOpened();
      expect(FakeWebSocket.instances).toHaveLength(1);
      unregister = registerOpenLoad("chat:p1", () => new Promise<never>(() => {}), (s) => "p1" in s.projects);
      const again = start();
      await vi.advanceTimersByTimeAsync(STREAM_WAIT_MS);
      await again;
      await socketOpened();
      expect(FakeWebSocket.instances).toHaveLength(2);
    } finally { unregister(); }
  });

  it("does not ask for a panel that was closed", async () => {
    vi.useFakeTimers();
    let messagesCalls = 0;
    stubDaemon(projectStub(() => false, (path) => {
      if (path === "/v1/coordinators/p1/messages?limit=1000") { messagesCalls++; return jsonResponse([entry(6, "before")]); }
      return undefined;
    }));
    const unregister = registerOpenLoad("chat:p1", () => loadChat("p1"), (s) => "p1" in s.projects);
    unregister();
    await start();
    await socketOpened();
    expect(messagesCalls).toBe(0);
    expect(FakeWebSocket.instances).toHaveLength(1);
  });

  it("drops an answer from a load that began before another start()", async () => {
    vi.useFakeTimers();
    let calls = 0;
    let giveLate!: (r: Response) => void;
    stubDaemon(projectStub(() => false, (path) => {
      if (path === "/v1/coordinators/p1/messages?limit=1000") {
        calls++;
        if (calls === 1) return new Promise<Response>((r) => { giveLate = r; });
        return jsonResponse([entry(6, "before")]);
      }
      return undefined;
    }));
    let unregister: () => void = () => {};
    try {
      await start();
      await socketOpened();
      FakeWebSocket.instances[0].emitOpen();
      unregister = registerOpenLoad("chat:p1", () => loadChat("p1"), (s) => "p1" in s.projects);
      const late = loadChat("p1"); // began under the first start()
      for (let i = 0; calls === 0 && i < 20; i++) await Promise.resolve(); // wait for its request to leave
      await start(); // a second start() reloads the chat itself
      await socketOpened();
      expect(getState().chat["p1"].map((m) => m.text)).toEqual(["before"]);
      giveLate(jsonResponse([entry(99, "late")]));
      await late;
      expect(getState().chat["p1"].map((m) => m.text)).toEqual(["before"]);
    } finally { unregister(); }
  });

  it("does not note a merge for the next sign-in when its refresh stops", async () => {
    vi.useFakeTimers();
    let giveRefresh!: (r: Response) => void;
    let refreshLeft = false;
    stubDaemon(projectStub(() => false, (path) => {
      if (path === "/v1/pull-requests/pr1:merge") return jsonResponse(null);
      if (path === "/v1/pull-requests/pr1") {
        if (!refreshLeft) return new Promise<Response>((r) => { giveRefresh = r; });
        return jsonResponse({ id: "pr1" });
      }
      return undefined;
    }));
    await start();
    await socketOpened();
    FakeWebSocket.instances[0].emitOpen();
    const held = mergePullRequest("pr1");
    for (let i = 0; !giveRefresh && i < 40; i++) await Promise.resolve();
    expect(giveRefresh).toBeDefined();
    await start(); // a new sign-in begins while the refresh is held
    refreshLeft = true;
    giveRefresh(jsonResponse({ id: "pr1" }));
    await held;
    expect(getState().merges).toEqual({});
  });

  it("does not clear a merge mark the next sign-in has begun", async () => {
    vi.useFakeTimers();
    let giveMerge!: (r: Response) => void;
    stubDaemon(projectStub(() => false, (path) => {
      if (path === "/v1/pull-requests/pr1:merge") return new Promise<Response>((r) => { giveMerge = r; });
      return undefined;
    }));
    await start();
    await socketOpened();
    FakeWebSocket.instances[0].emitOpen();
    const held = mergePullRequest("pr1").catch(() => undefined);
    for (let i = 0; !giveMerge && i < 40; i++) await Promise.resolve();
    expect(giveMerge).toBeDefined();
    await start(); // a new sign-in begins
    const next = mergePullRequest("pr1").catch(() => undefined);
    expect(getState().merges["pr1"]).toEqual({ busy: true, note: null });
    giveMerge(jsonResponse({ error: { message: "refused" } }, 409, { "content-type": "application/json" }));
    await held;
    // The new sign-in's own merge is still the one marked; the old one did not clear it.
    expect(getState().merges["pr1"]).toEqual({ busy: true, note: null });
    giveMerge(jsonResponse({ id: "pr1" }));
    await next;
    expect(getState().merges["pr1"]).toEqual({ busy: false, note: { ok: true, text: "Merged" } });
  });

  it("does not fill the store from loads that began before a new sign-in", async () => {
    vi.useFakeTimers();
    const held: Record<string, (r: Response) => void> = {};
    let pending = 0, armed = false;
    const hold = (path: string) => { pending++; return new Promise<Response>((give) => { held[path] = give; }); };
    stubDaemon(projectStub(() => false, (path) => {
      if (armed && (path === "/v1/accounts" || path === "/v1/pull-requests" || path.startsWith("/v1/projects/p1/side-chats"))) {
        if (pending < 3) return hold(path);
        return jsonResponse([]);
      }
      return undefined;
    }));
    await start();
    await socketOpened();
    FakeWebSocket.instances[0].emitOpen();
    armed = true;
    const accounts = loadAccounts();
    const prs = loadPullRequests();
    const chats = loadSideChats("p1");
    for (let i = 0; pending < 3 && i < 40; i++) await Promise.resolve();
    expect(pending).toBe(3);
    await start(); // a new sign-in begins
    held["/v1/accounts"](jsonResponse([{ id: "acc_late" }]));
    held["/v1/pull-requests"](jsonResponse([{ id: "pr_late" }]));
    held["/v1/projects/p1/side-chats"](jsonResponse([{ id: "chat_late" }]));
    await Promise.all([accounts, prs, chats]);
    expect(getState().accounts).toEqual({});
    expect(getState().pullRequests).toEqual({});
    expect(getState().sideChats).toEqual({});
  });

  it("writes a chat answer that was under way when the Cluster slept and woke without a restart", async () => {
    vi.useFakeTimers();
    let calls = 0;
    let giveLate!: (r: Response) => void;
    stubDaemon(projectStub(() => false, (path) => {
      if (path === "/v1/coordinators/p1/messages?limit=1000") {
        calls++;
        if (calls === 1) return new Promise<Response>((r) => { giveLate = r; });
        return jsonResponse([entry(6, "before")]);
      }
      return undefined;
    }));
    await start();
    await socketOpened();
    FakeWebSocket.instances[0].emitOpen();
    const late = loadChat("p1"); // under way when the Cluster goes to sleep
    markAsleep();
    await resumeWorkspace(); // wakes from lastSeq, without start(): nothing is reset
    await socketOpened();
    expect(getState().asleep).toBe(false);
    giveLate(jsonResponse([entry(6, "before"), entry(10, "arrived while asleep")]));
    await late;
    expect(getState().chat["p1"].map((m) => m.text)).toContain("arrived while asleep");
  });

  describe("a stream that dies without a close event", () => {
    /** A daemon at `head`, with the stream open; `answers` false makes health hang. */
    async function openStream() {
      vi.useFakeTimers();
      const daemon = { head: 5, answers: true };
      stubDaemon((path) => {
        if (path !== "/v1/health") return jsonResponse([]);
        if (!daemon.answers) return new Promise<Response>(() => {});
        return jsonResponse({ status: "ok", version: "0.4.1", engine: "native", last_seq: daemon.head, instance_id: "inst-1" });
      });
      vi.spyOn(console, "warn").mockImplementation(() => {});
      await start();
      await socketOpened();
      FakeWebSocket.instances[0].emitOpen();
      return daemon;
    }
    const sockets = () => FakeWebSocket.instances;
    const notice = (seq: number) => ({ data: JSON.stringify(ev(seq, "notice.posted", { project_id: "p1", kind: "now", text: `n${seq}` })) });

    it("reconnects from the last event when the daemon is ahead and nothing arrives", async () => {
      const daemon = await openStream();
      daemon.head = 9;
      await checkStreamFor(STREAM_GRACE_MS);
      expect(getState().connected).toBe(false);
      expect(sockets()[0].closed).toBe(true);
      await vi.advanceTimersByTimeAsync(1_000);
      expect(sockets()).toHaveLength(2);
      expect(sockets()[1].url).toMatch(/\/v1\/events\?cursor=5$/);
      sockets()[1].emitOpen();
      sockets()[1].onmessage?.(notice(6));
      expect(getState().lastSeq).toBe(6);
      // The stream it left has no say any more.
      sockets()[0].onmessage?.(notice(7));
      sockets()[0].emitClose();
      expect(getState().lastSeq).toBe(6);
      expect(getState().connected).toBe(true);
    });

    it.each(["the stream stays open", "the stream closed"])("starts over when the daemon was restored to an earlier event and %s", async (how) => {
      const daemon = await openStream();
      sockets()[0].onmessage?.(notice(40));
      daemon.head = 9;
      if (how === "the stream closed") {
        sockets()[0].emitClose();
        await vi.advanceTimersByTimeAsync(1_000);
      } else {
        await checkStreamFor(STREAM_GRACE_MS);
      }
      expect(sockets()).toHaveLength(2);
      expect(sockets()[1].url).toMatch(/\/v1\/events\?cursor=9$/);
      sockets()[1].emitOpen();
      // Its next event has a number this app saw before the restore.
      sockets()[1].onmessage?.({ data: JSON.stringify(ev(10, "project.updated", { id: "p1", name: "Tempo", status: "ready", parent_id: "p0" })) });
      expect(getState().projects["p1"]).toMatchObject({ status: "ready", parent_id: "p0" });
    });

    it("notices on its own", async () => {
      const daemon = await openStream();
      daemon.head = 9;
      await vi.advanceTimersByTimeAsync(STREAM_CHECK_MS * 2 + STREAM_GRACE_MS);
      expect(sockets().length).toBeGreaterThan(1);
    });

    it("leaves a quiet stream and a slow one that still moves alone", async () => {
      const daemon = await openStream();
      await checkStreamFor(STREAM_GRACE_MS);
      daemon.head = 9;
      const checked = checkStream();
      await vi.advanceTimersByTimeAsync(1_000);
      sockets()[0].onmessage?.(notice(6));
      await vi.advanceTimersByTimeAsync(STREAM_GRACE_MS);
      await checked;
      expect(sockets()).toHaveLength(1);
      expect(getState().connected).toBe(true);
    });

    it("gives up on a stream after two checks without an answer, and keeps trying until there is one", async () => {
      const daemon = await openStream();
      daemon.answers = false;
      await checkStreamFor(STREAM_WAIT_MS);
      expect(getState().connected).toBe(true);
      await checkStreamFor(STREAM_WAIT_MS);
      expect(getState().connected).toBe(false);
      // The probe before a reconnect hangs too: it must not hold the reconnect for good.
      await vi.advanceTimersByTimeAsync(STREAM_WAIT_MS);
      daemon.answers = true;
      for (let i = 0; i < 25 && sockets().length < 2; i++) await vi.advanceTimersByTimeAsync(1_000);
      expect(sockets()).toHaveLength(2);
      sockets()[1].emitOpen();
      expect(getState().connected).toBe(true);
    });

    it("tries again when a stream never opens", async () => {
      await openStream();
      sockets()[0].emitClose();
      await vi.advanceTimersByTimeAsync(1_000);
      expect(sockets()).toHaveLength(2);
      await vi.advanceTimersByTimeAsync(STREAM_WAIT_MS + 2_000);
      expect(sockets()).toHaveLength(3);
      expect(sockets()[1].closed).toBe(true);
    });

    async function checkStreamFor(ms: number) {
      const checked = checkStream();
      await vi.advanceTimersByTimeAsync(ms);
      await checked;
    }
  });

  it("routes worker.output events for shell terminals to onOutput subscribers", () => {
    const received: { data: string; seq: number }[] = [];
    const unsub = onOutput("sh-1", (chunk, seq) => received.push({ data: chunk.data_b64, seq }));
    const nextSeq = getState().lastSeq + 1;
    handleEvent(ev(nextSeq, "worker.output", {
      terminal_id: "sh-1", role: "shell", kind: "output", data_b64: "aGVsbG8=",
    }, null));
    unsub();
    expect(received).toEqual([{ data: "aGVsbG8=", seq: nextSeq }]);
  });
});
