import { afterEach, describe, expect, it, vi } from "vitest";
import {
  api, ApiError, apiMismatch, API_VERSION, ASLEEP_HEADER, daemonUrl, DEFAULT_DAEMON,
  isHostedPage, NotAvailable, observeActions, SAVING_HEADER, setAuthExpiredHandler,
  setDaemonUrl, setWorkspaceAsleepHandler, WAKE_HEADER, WorkspaceAsleepError, wsUrl,
} from "./api";

const respond = (status: number, body?: unknown, type = "application/json", extraHeaders?: Record<string, string>) =>
  vi.stubGlobal("fetch", vi.fn(async () => new Response(body === undefined ? null : typeof body === "string" ? body : JSON.stringify(body),
    { status, headers: { ...(body === undefined ? {} : { "content-type": type }), ...extraHeaders } })));

afterEach(() => vi.unstubAllGlobals());

describe("api errors", () => {
  it("reads a bare 404 as a route the daemon does not serve yet", async () => {
    respond(404);
    await expect(api.transcript("t1")).rejects.toBeInstanceOf(NotAvailable);
  });
  it("reads 405 and 501 the same way", async () => {
    respond(405);
    await expect(api.cancel("t1")).rejects.toBeInstanceOf(NotAvailable);
    respond(501);
    await expect(api.relaunch("t1")).rejects.toBeInstanceOf(NotAvailable);
  });
  it("keeps a daemon not_found as a real error", async () => {
    respond(404, { error: { code: "not_found", message: "resource not found" } });
    const e = await api.task("nope").catch((x) => x);
    expect(e).toBeInstanceOf(ApiError);
    expect(e.code).toBe("not_found");
  });
  it("surfaces the daemon's error message", async () => {
    respond(409, { error: { code: "conflict", message: "task already finished" } });
    await expect(api.cancel("t1")).rejects.toThrow("task already finished (409)");
  });
  it("treats 202 as success with no body", async () => {
    respond(202);
    await expect(api.steer("t1", "hi")).resolves.toBeUndefined();
  });
  it("reads a sent coordinator message's id and state from its 202", async () => {
    respond(202, { coordinator_id: "p", confirmed: false, accepted_at: "t", message_id: "msg_1", state: "queued" });
    await expect(api.sendChat("p", "hi", true)).resolves.toMatchObject({ message_id: "msg_1", state: "queued" });
    expect(JSON.parse(String(vi.mocked(fetch).mock.calls[0][1]?.body))).toEqual({ text: "hi", queue: true });
    respond(202);
    await expect(api.sendChat("p", "hi")).resolves.toBeUndefined();
  });
});

describe("while a snapshot is being saved", () => {
  const saving = () => new Response(JSON.stringify({ error: { code: "saving", message: "Quark is saving a snapshot" } }),
    { status: 503, headers: { "content-type": "application/json", [SAVING_HEADER]: "1" } });
  afterEach(() => vi.useRealTimers());

  it("sends a message again until it is through", async () => {
    vi.useFakeTimers();
    const answers = [saving(), saving(), new Response(null, { status: 202 })];
    vi.stubGlobal("fetch", vi.fn(async () => answers.shift()!));
    const sent = api.sendChat("p", "hi");
    await vi.advanceTimersByTimeAsync(5_000);
    await expect(sent).resolves.toBeUndefined();
    const calls = vi.mocked(fetch).mock.calls;
    expect(calls).toHaveLength(3);
    expect(calls.map((c) => JSON.parse(String(c[1]?.body)).text)).toEqual(["hi", "hi", "hi"]);
  });
  it("answers the health check at once, and never repeats another 503", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => saving()));
    await expect(api.health()).rejects.toMatchObject({ status: 503, code: "saving" });
    respond(503, { error: { code: "waking", message: "Quark is waking up." } });
    await expect(api.sendChat("p", "hi")).rejects.toThrow("Quark is waking up");
    expect(fetch).toHaveBeenCalledTimes(1);
  });
});

describe("decisions", () => {
  it("answers with who answered and returns the decision", async () => {
    const answered = { id: "d 1", project_id: "p", question: "q", state: "answered", answer: "yes", answered_by: "matt", opened_at: "t", answered_at: "t" };
    respond(200, answered);
    await expect(api.answerDecision("d 1", { answer: "yes", answered_by: "matt" })).resolves.toEqual(answered);
    const [url, init] = vi.mocked(fetch).mock.calls[0];
    expect(String(url)).toMatch(/\/v1\/decisions\/d%201:answer$/);
    expect(init?.method).toBe("POST");
    expect(JSON.parse(String(init?.body))).toEqual({ answer: "yes", answered_by: "matt" });
  });
});

describe("memory", () => {
  it("accepts a proposal with edited text under its Project", async () => {
    const accepted = { id: "mpr 1", project_id: "p", text: "edited", evidence: { files: [] }, source: "worker", state: "accepted", proposed_at: "t" };
    respond(200, accepted);
    await expect(api.acceptMemoryProposal("p", "mpr 1", { text: "edited" })).resolves.toEqual(accepted);
    const [url, init] = vi.mocked(fetch).mock.calls[0];
    expect(String(url)).toMatch(/\/v1\/projects\/p\/memory\/proposals\/mpr%201:accept$/);
    expect(init?.method).toBe("POST");
    expect(JSON.parse(String(init?.body))).toEqual({ text: "edited" });
  });
  it("filters proposals by state", async () => {
    respond(200, []);
    await api.memoryProposals("p", "proposed");
    expect(String(vi.mocked(fetch).mock.calls[0][0])).toMatch(/\/v1\/projects\/p\/memory\/proposals\?state=proposed$/);
  });
});

describe("dispatch test", () => {
  it("posts the description to the Project's dispatch:test", async () => {
    const result = { project_id: "p 1", decided_by: "coordinator", summary: "s", rule: null, chosen: null, candidates: [],
      resolution: { status: "off", notes: [] }, classifier: { provider: "none" } };
    respond(200, result);
    await expect(api.testDispatch("p 1", "Rename a field")).resolves.toEqual(result);
    const [url, init] = vi.mocked(fetch).mock.calls[0];
    expect(String(url)).toMatch(/\/v1\/projects\/p%201\/dispatch:test$/);
    expect(init?.method).toBe("POST");
    expect(JSON.parse(String(init?.body))).toEqual({ description: "Rename a field" });
  });
  it("sends unsaved rules as the draft to test", async () => {
    respond(200, {});
    const draft = { default_select: null, rules: [], default: [{ harness: "codex" }] };
    await api.testDispatch("p", "Rename a field", draft);
    expect(JSON.parse(String(vi.mocked(fetch).mock.calls[0][1]?.body))).toEqual({ description: "Rename a field", draft });
  });
  it("loads the rules and saves them against the revision they were loaded at", async () => {
    const rules = { project_id: "p 1", revision: "abc", commit: "def", classifier: { provider: "none" }, default_select: "ordered" as const,
      rules: [{ name: "big", when: "A big feature.", candidates: [{ harness: "claude-code", effort: "high" }] }], default: [{ harness: "codex" }] };
    respond(200, rules);
    await expect(api.dispatchRules("p 1")).resolves.toEqual(rules);
    expect(String(vi.mocked(fetch).mock.calls[0][0])).toMatch(/\/v1\/projects\/p%201\/dispatch$/);
    respond(200, rules);
    const { default_select, rules: list, default: fallback } = rules;
    await api.saveDispatchRules("p 1", { default_select, rules: list, default: fallback }, "abc");
    const [url, init] = vi.mocked(fetch).mock.calls[0];
    expect(String(url)).toMatch(/\/v1\/projects\/p%201\/dispatch$/);
    expect(init?.method).toBe("PUT");
    expect(JSON.parse(String(init?.body))).toEqual({ revision: "abc", default_select, rules: list, default: fallback });
  });
});

describe("api version", () => {
  it("accepts a daemon on the same contract, and one from before api_version existed", () => {
    expect(apiMismatch(API_VERSION, API_VERSION, "0.1.0")).toBeNull();
    expect(apiMismatch(API_VERSION, undefined, "0.1.0")).toBeNull();
    expect(apiMismatch(undefined, undefined, "0.0.1")).toBeNull();
  });
  it("accepts a newer daemon that still serves this app's contract", () => {
    expect(apiMismatch(API_VERSION + 1, API_VERSION, "0.3.0")).toBeNull();
  });
  it("says which side to update", () => {
    expect(apiMismatch(API_VERSION + 1, API_VERSION + 1, "0.3.0")).toMatch(/newer than this app/);
    expect(apiMismatch(API_VERSION - 1, API_VERSION - 1, "0.0.1")).toMatch(/older than this app/);
  });
});

describe("hosted mode, headers, and asleep responses", () => {
  it("always sends Accept: application/json and sends X-Quark-Wake when wake is true", async () => {
    respond(200, { status: "ok", version: "0.4.1", engine: "native", last_seq: 1 });
    await api.health({ wake: true });
    const [, init] = vi.mocked(fetch).mock.calls[0];
    const headers = new Headers(init?.headers);
    expect(headers.get("accept")).toBe("application/json");
    expect(headers.get(WAKE_HEADER)).toBe("1");
  });

  it("locks daemonUrl to location.origin when quark-hosted meta tag is present", () => {
    vi.stubGlobal("document", {
      querySelector: (sel: string) => (sel === 'meta[name="quark-hosted"]' ? {} : null),
    });
    vi.stubGlobal("location", {
      origin: "https://workspace.example.com",
      search: "?daemon=http://127.0.0.1:9999",
    });
    expect(isHostedPage()).toBe(true);
    expect(daemonUrl()).toBe("https://workspace.example.com");
    expect(wsUrl("/v1/events")).toBe("wss://workspace.example.com/v1/events");
    setDaemonUrl("http://127.0.0.1:9999");
    expect(daemonUrl()).toBe("https://workspace.example.com");

    vi.unstubAllGlobals();
    expect(isHostedPage()).toBe(false);
    setDaemonUrl(DEFAULT_DAEMON);
  });

  it("uses the page's own directory as the daemon under a base path", () => {
    vi.stubGlobal("document", {
      querySelector: (sel: string) => (sel === 'meta[name="quark-hosted"]' ? {} : null),
    });
    vi.stubGlobal("location", { origin: "http://quark.localhost:8091", pathname: "/dp/dp_1/", search: "" });
    expect(daemonUrl()).toBe("http://quark.localhost:8091/dp/dp_1");
    expect(wsUrl("/v1/events")).toBe("ws://quark.localhost:8091/dp/dp_1/v1/events");
    vi.stubGlobal("location", { origin: "https://w.example.com", pathname: "/", search: "" });
    expect(daemonUrl()).toBe("https://w.example.com");
    vi.unstubAllGlobals();
    setDaemonUrl(DEFAULT_DAEMON);
  });

  it("throws WorkspaceAsleepError only when 503 includes ASLEEP_HEADER", async () => {
    respond(503, { error: { code: "asleep", message: "sleeping" } }, "application/json", { [ASLEEP_HEADER]: "1" });
    const e1 = await api.health().catch((x) => x);
    expect(e1).toBeInstanceOf(WorkspaceAsleepError);
    expect(e1.asleep).toBe(true);

    respond(503, { error: { code: "unavailable", message: "tmux down" } });
    const e2 = await api.health().catch((x) => x);
    expect(e2).toBeInstanceOf(ApiError);
    expect(e2).not.toBeInstanceOf(WorkspaceAsleepError);
  });

  it("calls shell endpoints", async () => {
    const shell = { id: "shell-1", project_id: "p1", role: "shell", title: "shell", cols: 80, rows: 24 };
    respond(200, [shell]);
    await expect(api.shells("p1")).resolves.toEqual([shell]);
    expect(String(vi.mocked(fetch).mock.calls[0][0])).toMatch(/\/v1\/projects\/p1\/shells$/);

    respond(201, shell);
    await expect(api.createShell("p1")).resolves.toEqual(shell);
    expect(vi.mocked(fetch).mock.calls[0][1]?.method).toBe("POST");
    expect(String(vi.mocked(fetch).mock.calls[0][0])).toMatch(/\/v1\/projects\/p1\/shells$/);

    respond(204);
    await expect(api.closeShell("shell-1")).resolves.toBeUndefined();
    expect(vi.mocked(fetch).mock.calls[0][1]?.method).toBe("DELETE");
    expect(String(vi.mocked(fetch).mock.calls[0][0])).toMatch(/\/v1\/shells\/shell-1$/);
  });
});

describe("audit calls through req", () => {
  it("keeps a 501's code as an ApiError, and says nothing about the action", async () => {
    const seen: unknown[] = [];
    observeActions((m, p, ok) => seen.push([m, p, ok]));
    try {
      respond(501, { error: { code: "audit_log_disabled", message: "not available here" } });
      const e = await api.auditLogSettings().catch((x) => x);
      expect(e).toBeInstanceOf(ApiError);
      expect(e).toMatchObject({ status: 501, code: "audit_log_disabled" });
      expect(seen).toEqual([]);
      respond(200, { status: "ok" });
      await api.health();
      expect(seen).toEqual([["GET", "/v1/health", true]]);
    } finally { observeActions(null); }
  });

  it("still turns a plain 501 into NotAvailable for other callers", async () => {
    respond(501, { error: { code: "whatever", message: "nope" } });
    await expect(api.health()).rejects.toBeInstanceOf(NotAvailable);
  });

  it("handles a 401 and an asleep 503 like every other req call", async () => {
    let expired: string | null | undefined;
    let asleep = false;
    setAuthExpiredHandler((code) => { expired = code; });
    setWorkspaceAsleepHandler(() => { asleep = true; });
    try {
      respond(401, { error: { code: "not_signed_in", message: "sign in again" } });
      await expect(api.auditLogSettings()).rejects.toMatchObject({ status: 401, code: "not_signed_in" });
      expect(expired).toBe("not_signed_in");
      respond(503, { error: { code: "workspace_asleep", message: "asleep" } }, "application/json", { [ASLEEP_HEADER]: "1" });
      await expect(api.auditLog({})).rejects.toBeInstanceOf(WorkspaceAsleepError);
      expect(asleep).toBe(true);
    } finally { setAuthExpiredHandler(null); setWorkspaceAsleepHandler(null); }
  });
});
