import { afterEach, describe, expect, it, vi } from "vitest";
import { checkWebSession, noteWebSession, resetWebSessionForTests, setUnknownWebSessionHandler, WEB_SESSION_CHECK_MS, watchWebSession, webSessionId } from "./webSession";
import { beginSignin, currentSignin, signinMovedSince } from "./api/client";

function hosted() {
  vi.stubGlobal("document", {
    querySelector: (sel: string) => (sel === 'meta[name="quark-hosted"]' ? {} : null),
    visibilityState: "visible",
    addEventListener: vi.fn(),
  });
  vi.stubGlobal("window", { addEventListener: vi.fn() });
  vi.stubGlobal("location", { reload: vi.fn(), origin: "https://cloud.example", pathname: "/dp/dp_1/" });
}

const status = (code: number) => vi.fn(async () => new Response("{}", { status: code }));

const trade = (session: string | null, ok = true) => vi.fn(async () => new Response(
  JSON.stringify({ access_token: "tok", expires_in: 900, session }), { status: ok ? 200 : 503 }));

afterEach(() => { vi.unstubAllGlobals(); resetWebSessionForTests(); });

describe("web session", () => {
  it("records the first session and reloads, never settling, on a different one", async () => {
    hosted();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    expect(webSessionId()).toBe("s-alice");
    vi.stubGlobal("fetch", trade("s-bob"));
    const p = checkWebSession();
    await expect(Promise.race([p.then(() => "settled"), new Promise((r) => setTimeout(() => r("pending"), 25))])).resolves.toBe("pending");
    expect((globalThis as any).location.reload).toHaveBeenCalledTimes(1);
  });

  it("keeps the page when the check fails or the same sign-in answers", async () => {
    hosted();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    vi.stubGlobal("fetch", trade("s-alice", false));
    await expect(checkWebSession()).resolves.toBe(false);
    vi.stubGlobal("fetch", vi.fn(async () => { throw new Error("offline"); }));
    await expect(checkWebSession()).resolves.toBe(false);
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
  });

  it("does not ask while not a hosted page, and watchWebSession checks at load", async () => {
    vi.stubGlobal("document", { querySelector: () => null, visibilityState: "visible", addEventListener: vi.fn() });
    const fetch = vi.fn();
    vi.stubGlobal("fetch", fetch);
    await expect(checkWebSession()).resolves.toBe(false);
    expect(fetch).not.toHaveBeenCalled();
    hosted();
    vi.stubGlobal("fetch", trade("s-first"));
    const winAdd = (globalThis as any).window.addEventListener as ReturnType<typeof vi.fn>;
    const docAdd = (globalThis as any).document.addEventListener as ReturnType<typeof vi.fn>;
    watchWebSession();
    await vi.waitFor(() => expect(webSessionId()).toBe("s-first"));
    // Focus/visibility are the store's watchStream's, not a second set here.
    expect(winAdd).not.toHaveBeenCalled();
    expect(docAdd).not.toHaveBeenCalled();
  });

  it("counts a check that never answers as could-not-be-checked, and loads on", async () => {
    hosted();
    vi.useFakeTimers();
    vi.stubGlobal("fetch", vi.fn(() => new Promise<Response>(() => {})));
    const p = checkWebSession();
    let settled = false;
    void p.then(() => { settled = true; });
    await vi.advanceTimersByTimeAsync(WEB_SESSION_CHECK_MS - 1);
    expect(settled).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    await expect(p).resolves.toBe(false);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
    vi.useRealTimers();
  });

  it("stops waiting requests before the reload for a changed sign-in", async () => {
    hosted();
    vi.stubGlobal("fetch", trade("s-alice"));
    await checkWebSession();
    const before = currentSignin();
    vi.stubGlobal("fetch", trade("s-bob"));
    const p = checkWebSession();
    await vi.waitFor(() => expect((globalThis as any).location.reload).toHaveBeenCalledTimes(1));
    expect(signinMovedSince(before)).toBe(true);
    expect(currentSignin()).not.toBe(before);
    await expect(Promise.race([p.then(() => "settled"), new Promise((r) => setTimeout(() => r("pending"), 10))])).resolves.toBe("pending");
  });

  it("noteWebSession distinguishes first, same and changed", () => {
    expect(noteWebSession("s-a")).toBe("first");
    expect(noteWebSession("s-a")).toBe("same");
    expect(noteWebSession(null)).toBe("same");
    expect(noteWebSession("s-b")).toBe("changed");
  });

  it("reloads on a 401 once an id is known, and changes nothing on a 401 before one", async () => {
    hosted();
    vi.stubGlobal("fetch", status(401));
    await expect(checkWebSession()).resolves.toBe(false);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
    // No id was learned, so asking again changes nothing: no second request.
    const fetchMock = vi.fn(async () => new Response("{}", { status: 401 }));
    vi.stubGlobal("fetch", fetchMock);
    await expect(checkWebSession()).resolves.toBe(false);
    expect(fetchMock).not.toHaveBeenCalled();
    resetWebSessionForTests();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    vi.stubGlobal("fetch", status(401));
    const p = checkWebSession();
    await vi.waitFor(() => expect((globalThis as any).location.reload).toHaveBeenCalledTimes(1));
    await expect(Promise.race([p.then(() => "settled"), new Promise((r) => setTimeout(() => r("pending"), 10))])).resolves.toBe("pending");
  });

  it("starts afresh once when the first id arrives after data was loaded without one, and not again", async () => {
    hosted();
    const fresh = vi.fn(() => { void checkWebSession(); });
    setUnknownWebSessionHandler(fresh);
    // Load check fails transiently; the page loads data anyway.
    vi.stubGlobal("fetch", status(503));
    await expect(checkWebSession()).resolves.toBe(false);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
    // The first id arrives on a later check: one fresh start, and the ask
    // settles even though the handler starts a new check of its own.
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(Promise.race([
      checkWebSession().then(() => "settled"),
      new Promise((r) => setTimeout(() => r("pending"), 1000)),
    ])).resolves.toBe("settled");
    expect(fresh).toHaveBeenCalledTimes(1);
    expect(webSessionId()).toBe("s-alice");
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
    // The same id again starts nothing more.
    await expect(checkWebSession()).resolves.toBe(false);
    expect(fresh).toHaveBeenCalledTimes(1);
  });

  it("starts afresh once on a 401 after data was loaded without an id, and again if that repeats on the next load", async () => {
    hosted();
    const fresh = vi.fn();
    setUnknownWebSessionHandler(fresh);
    vi.stubGlobal("fetch", status(503));
    await expect(checkWebSession()).resolves.toBe(false);
    vi.stubGlobal("fetch", status(401));
    await expect(checkWebSession()).resolves.toBe(false);
    expect(fresh).toHaveBeenCalledTimes(1);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
    expect(webSessionId()).toBeNull();
    // The next load repeats the failure, then the 401: one fresh start again.
    resetWebSessionForTests();
    setUnknownWebSessionHandler(fresh);
    vi.stubGlobal("fetch", status(503));
    await expect(checkWebSession()).resolves.toBe(false);
    vi.stubGlobal("fetch", status(401));
    await expect(checkWebSession()).resolves.toBe(false);
    expect(fresh).toHaveBeenCalledTimes(2);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
  });

  it("starts afresh once when a 200 without a session id is followed by an id", async () => {
    hosted();
    const fresh = vi.fn();
    setUnknownWebSessionHandler(fresh);
    vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ access_token: "tok", expires_in: 900 }), { status: 200 })));
    await expect(checkWebSession()).resolves.toBe(false);
    expect(webSessionId()).toBeNull();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    expect(fresh).toHaveBeenCalledTimes(1);
    expect(webSessionId()).toBe("s-alice");
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
  });

  it("counts a 404 once an id is known as a failed check, so another id still reloads", async () => {
    hosted();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    vi.stubGlobal("fetch", status(404));
    await expect(checkWebSession()).resolves.toBe(false);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
    vi.stubGlobal("fetch", trade("s-bob"));
    const p = checkWebSession();
    await vi.waitFor(() => expect((globalThis as any).location.reload).toHaveBeenCalledTimes(1));
    await expect(Promise.race([p.then(() => "settled"), new Promise((r) => setTimeout(() => r("pending"), 10))])).resolves.toBe("pending");
  });

  it("after a 401 with no id known, asks again only after a new sign-in begins", async () => {
    hosted();
    vi.stubGlobal("fetch", status(401));
    await expect(checkWebSession()).resolves.toBe(false);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
    // Focus or a timer asking again makes no request.
    const fetchMock = vi.fn(async () => new Response("{}", { status: 401 }));
    vi.stubGlobal("fetch", fetchMock);
    await expect(checkWebSession()).resolves.toBe(false);
    expect(fetchMock).not.toHaveBeenCalled();
    // A new sign-in beginning (as start() does) asks again and learns the id.
    beginSignin();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    expect(webSessionId()).toBe("s-alice");
    // And from then on, a different id reloads as usual.
    vi.stubGlobal("fetch", trade("s-bob"));
    const p = checkWebSession();
    await vi.waitFor(() => expect((globalThis as any).location.reload).toHaveBeenCalledTimes(1));
    await expect(Promise.race([p.then(() => "settled"), new Promise((r) => setTimeout(() => r("pending"), 10))])).resolves.toBe("pending");
  });

  it("asks again once an id is learned through a token trade after a 401 with nothing loaded", async () => {
    hosted();
    vi.stubGlobal("fetch", status(401));
    await expect(checkWebSession()).resolves.toBe(false);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
    // The id arrives through a token trade, with no new sign-in begun here.
    expect(noteWebSession("s-alice")).toBe("first");
    vi.stubGlobal("fetch", trade("s-bob"));
    const p = checkWebSession();
    await vi.waitFor(() => expect((globalThis as any).location.reload).toHaveBeenCalledTimes(1));
    await expect(Promise.race([p.then(() => "settled"), new Promise((r) => setTimeout(() => r("pending"), 10))])).resolves.toBe("pending");
  });

  it("asks again once an id is learned through a token trade after a 404", async () => {
    hosted();
    vi.stubGlobal("fetch", status(404));
    await expect(checkWebSession()).resolves.toBe(false);
    expect(noteWebSession("s-alice")).toBe("first");
    vi.stubGlobal("fetch", trade("s-bob"));
    const p = checkWebSession();
    await vi.waitFor(() => expect((globalThis as any).location.reload).toHaveBeenCalledTimes(1));
    await expect(Promise.race([p.then(() => "settled"), new Promise((r) => setTimeout(() => r("pending"), 10))])).resolves.toBe("pending");
  });

  it("a 401 answered after a new sign-in began does not stop asking for the new one", async () => {
    hosted();
    let answer!: (r: Response) => void;
    vi.stubGlobal("fetch", vi.fn(() => new Promise<Response>((resolve) => { answer = resolve; })));
    const p = checkWebSession();
    // A new sign-in begins while the ask is under way.
    beginSignin();
    answer(new Response("{}", { status: 401 }));
    await expect(p).resolves.toBe(false);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
    // The next check asks again instead of staying stopped.
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    expect(webSessionId()).toBe("s-alice");
  });

  it("does not reload when the first id arrives before anything was loaded without one", async () => {
    hosted();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    expect(webSessionId()).toBe("s-alice");
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
  });

  it("stops asking after a 404 before any id is known: no session endpoint here", async () => {
    hosted();
    vi.stubGlobal("fetch", status(404));
    await expect(checkWebSession()).resolves.toBe(false);
    const fetchMock = vi.fn(async () => new Response("{}", { status: 404 }));
    vi.stubGlobal("fetch", fetchMock);
    await expect(checkWebSession()).resolves.toBe(false);
    expect(fetchMock).not.toHaveBeenCalled();
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
  });
  it("an event during a running ask gets exactly one more ask, for two events too", async () => {
    hosted();
    let resolveFirst!: (r: Response) => void;
    const fetchMock = vi.fn()
      .mockImplementationOnce(() => new Promise<Response>((resolve) => { resolveFirst = resolve; }))
      .mockImplementation(async () => new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 }));
    vi.stubGlobal("fetch", fetchMock);
    const first = checkWebSession();
    const e1 = checkWebSession({ event: true });
    const e2 = checkWebSession({ event: true });
    resolveFirst(new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 }));
    await expect(Promise.all([first, e1, e2])).resolves.toEqual([false, false, false]);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect((globalThis as any).location.reload).not.toHaveBeenCalled();
  });

  it("an event during the follow-up ask gets one more after it", async () => {
    hosted();
    const resolvers: ((r: Response) => void)[] = [];
    const fetchMock = vi.fn(() => new Promise<Response>((resolve) => { resolvers.push(resolve); }));
    vi.stubGlobal("fetch", fetchMock);
    const answer = () => new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 });
    const first = checkWebSession();
    const e1 = checkWebSession({ event: true });
    resolvers[0](answer());
    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(2));
    const e2 = checkWebSession({ event: true });
    resolvers[1](answer());
    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(3));
    resolvers[2](answer());
    await expect(Promise.all([first, e1, e2])).resolves.toEqual([false, false, false]);
    expect(fetchMock).toHaveBeenCalledTimes(3);
  });

  it("the follow-up ask reloads on a 401", async () => {
    hosted();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    let resolveFirst!: (r: Response) => void;
    const fetchMock = vi.fn()
      .mockImplementationOnce(() => new Promise<Response>((resolve) => { resolveFirst = resolve; }))
      .mockImplementation(status(401));
    vi.stubGlobal("fetch", fetchMock);
    const first = checkWebSession();
    const event = checkWebSession({ event: true });
    resolveFirst(new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 }));
    await expect(first).resolves.toBe(false);
    await vi.waitFor(() => expect((globalThis as any).location.reload).toHaveBeenCalledTimes(1));
    await expect(Promise.race([event.then(() => "settled"), new Promise((r) => setTimeout(() => r("pending"), 10))])).resolves.toBe("pending");
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it("the follow-up ask reloads on another id", async () => {
    hosted();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    let resolveFirst!: (r: Response) => void;
    const fetchMock = vi.fn()
      .mockImplementationOnce(() => new Promise<Response>((resolve) => { resolveFirst = resolve; }))
      .mockImplementation(trade("s-bob"));
    vi.stubGlobal("fetch", fetchMock);
    const first = checkWebSession();
    const event = checkWebSession({ event: true });
    resolveFirst(new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 }));
    await expect(first).resolves.toBe(false);
    await vi.waitFor(() => expect((globalThis as any).location.reload).toHaveBeenCalledTimes(1));
    await expect(Promise.race([event.then(() => "settled"), new Promise((r) => setTimeout(() => r("pending"), 10))])).resolves.toBe("pending");
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it("no follow-up ask when the first ask already reloads", async () => {
    hosted();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    let resolveFirst!: (r: Response) => void;
    const fetchMock = vi.fn().mockImplementationOnce(() => new Promise<Response>((resolve) => { resolveFirst = resolve; }));
    vi.stubGlobal("fetch", fetchMock);
    const first = checkWebSession();
    const event = checkWebSession({ event: true });
    resolveFirst(new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-bob" }), { status: 200 }));
    await vi.waitFor(() => expect((globalThis as any).location.reload).toHaveBeenCalledTimes(1));
    await expect(Promise.race([Promise.all([first, event]).then(() => "settled"), new Promise((r) => setTimeout(() => r("pending"), 25))])).resolves.toBe("pending");
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("no follow-up ask on a 404 or a 401 with no id known", async () => {
    hosted();
    for (const firstStatus of [404, 401]) {
      resetWebSessionForTests();
      let resolveFirst!: (r: Response) => void;
      const fetchMock = vi.fn()
        .mockImplementationOnce(() => new Promise<Response>((resolve) => { resolveFirst = resolve; }))
        .mockImplementation(async () => new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 }));
      vi.stubGlobal("fetch", fetchMock);
      const first = checkWebSession();
      const event = checkWebSession({ event: true });
      resolveFirst(new Response("{}", { status: firstStatus }));
      await expect(Promise.all([first, event])).resolves.toEqual([false, false]);
      expect(fetchMock).toHaveBeenCalledTimes(1);
    }
  });

  it("an event from before a new sign-in does not act on the new one", async () => {
    hosted();
    let resolveFirst!: (r: Response) => void;
    const fetchMock = vi.fn()
      .mockImplementationOnce(() => new Promise<Response>((resolve) => { resolveFirst = resolve; }))
      .mockImplementation(async () => new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 }));
    vi.stubGlobal("fetch", fetchMock);
    const first = checkWebSession();
    const event = checkWebSession({ event: true });
    beginSignin();
    resolveFirst(new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 }));
    await expect(Promise.all([first, event])).resolves.toEqual([false, false]);
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("asks nothing on its own while idle", async () => {
    hosted();
    vi.stubGlobal("fetch", trade("s-alice"));
    await expect(checkWebSession()).resolves.toBe(false);
    const fetchMock = vi.fn(async () => new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 }));
    vi.stubGlobal("fetch", fetchMock);
    await new Promise((r) => setTimeout(r, 25));
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("an event after a new sign-in during a running ask still gets a follow-up", async () => {
    hosted();
    let resolveFirst!: (r: Response) => void;
    const fetchMock = vi.fn()
      .mockImplementationOnce(() => new Promise<Response>((resolve) => { resolveFirst = resolve; }))
      .mockImplementation(async () => new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 }));
    vi.stubGlobal("fetch", fetchMock);
    const first = checkWebSession();
    const firstEvent = checkWebSession({ event: true });
    // A new sign-in begins, then another event arrives, still during the ask.
    beginSignin();
    const secondEvent = checkWebSession({ event: true });
    resolveFirst(new Response(JSON.stringify({ access_token: "tok", expires_in: 900, session: "s-alice" }), { status: 200 }));
    await expect(Promise.all([first, firstEvent, secondEvent])).resolves.toEqual([false, false, false]);
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

});
