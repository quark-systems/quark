import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, beginSignin, connectionId, ConnectionMovedError, daemonFetch, daemonUrl, DEFAULT_DAEMON, deviceToken, forgetDeviceToken, localDaemonUrl, localReq, needsCode, req, SAVING_HEADER, setAuthExpiredHandler, setDaemonUrl, setDeviceTokenSource, setRemoteConnection, setTokenSource, SigninMovedError, socketTo, type DataPlaneToken } from "./client";

const conn = { control: "https://cp.example.com", dataPlane: "dp_1", name: "pilot" };

afterEach(() => {
  setRemoteConnection(null);
  setTokenSource(null);
  setDeviceTokenSource(null);
  setAuthExpiredHandler(null);
  vi.unstubAllGlobals();
});

describe("remote data plane requests", () => {
  it("sends the data plane's token and asks for a fresh one once on 401", async () => {
    const tokens = ["t-old", "t-new"];
    const asked: boolean[] = [];
    setTokenSource(async (_c, fresh) => {
      asked.push(fresh);
      return { token: tokens.shift()!, address: "https://dp.example.com", role: "admin", expires_in: 900 };
    });
    setRemoteConnection(conn, "https://dp.example.com");
    const seen: (string | null)[] = [];
    vi.stubGlobal("fetch", vi.fn(async (_u: string, init: RequestInit) => {
      const auth = new Headers(init.headers).get("authorization");
      seen.push(auth);
      return new Response("{}", { status: auth === "Bearer t-new" ? 200 : 401 });
    }));
    const r = await daemonFetch(daemonUrl() + "/v1/health");
    expect(r.status).toBe(200);
    expect(seen).toEqual(["Bearer t-old", "Bearer t-new"]);
    expect(asked).toEqual([false, true]);
  });

  it("treats a refused Quark Cloud sign-in as this connection's 401, and passes other failures on", async () => {
    let expired = 0;
    setAuthExpiredHandler(() => { expired++; });
    setRemoteConnection(conn, "https://dp.example.com");
    vi.stubGlobal("fetch", vi.fn(async () => new Response("{}")));
    setTokenSource(async () => { throw "signed out by the control plane; sign in again"; });
    const e = await daemonFetch(daemonUrl() + "/v1/health").catch((x) => x);
    expect(e).toBeInstanceOf(ApiError);
    expect((e as ApiError).status).toBe(401);
    expect(expired).toBe(1);
    setTokenSource(async () => { throw new Error("error sending request"); });
    await expect(daemonFetch(daemonUrl() + "/v1/health")).rejects.toThrow(/sending request/);
    expect(expired).toBe(1);
  });

  it("leaves Local alone when the Cluster's token or refusal arrives after the switch", async () => {
    let expired = 0;
    setAuthExpiredHandler(() => { expired++; });
    const f = vi.fn(async () => new Response("{}"));
    vi.stubGlobal("fetch", f);
    let settle!: { give: (t: DataPlaneToken) => void; refuse: (e: unknown) => void };
    setTokenSource(() => new Promise((give, refuse) => { settle = { give, refuse }; }));

    setRemoteConnection(conn, "https://dp.example.com");
    const late = daemonFetch(daemonUrl() + "/v1/health").catch((x) => x);
    setRemoteConnection(null);
    settle.give({ token: "t", address: "https://dp-moved.example.com", role: null, expires_in: 900 });
    expect(await late).toBeInstanceOf(ConnectionMovedError);
    expect([connectionId(), daemonUrl()]).toEqual(["local", DEFAULT_DAEMON]);

    setRemoteConnection(conn, "https://dp.example.com");
    const refused = daemonFetch(daemonUrl() + "/v1/health").catch((x) => x);
    setRemoteConnection(null);
    settle.refuse("not signed in");
    expect(await refused).toBeInstanceOf(ConnectionMovedError);
    expect([connectionId(), expired]).toEqual(["local", 0]);
    expect(f).not.toHaveBeenCalled();
  });

  it("does not mark Local signed out when the Cluster's 401 arrives after the switch", async () => {
    let expired = 0;
    setAuthExpiredHandler(() => { expired++; });
    setTokenSource(async () => ({ token: "t", address: null, role: null, expires_in: 900 }));
    let answer!: (r: Response) => void;
    const f = vi.fn(() => new Promise<Response>((r) => { answer = r; }));
    vi.stubGlobal("fetch", f);
    setRemoteConnection(conn, "https://dp.example.com");
    const call = req("GET", "/v1/projects").catch((x) => x);
    await vi.waitFor(() => expect(f).toHaveBeenCalledTimes(1));
    setRemoteConnection(null);
    answer(new Response("{}", { status: 401 }));
    expect(((await call) as ApiError).status).toBe(401);
    expect(f).toHaveBeenCalledTimes(1);
    expect(expired).toBe(0);
  });

  it("never sends the token to another host", async () => {
    setTokenSource(async () => ({ token: "t", address: "https://dp.example.com", role: null, expires_in: 900 }));
    setRemoteConnection(conn, "https://dp.example.com");
    const f = vi.fn(async (_u: string, init: RequestInit) => {
      expect(new Headers(init.headers).get("authorization")).toBeNull();
      return new Response("x");
    });
    vi.stubGlobal("fetch", f);
    await daemonFetch("https://elsewhere.example.com/x");
    await daemonFetch("https://dp.example.com.evil.example/x");
    expect(f).toHaveBeenCalledTimes(2);
  });

  describe("a WebSocket's token", () => {
    const answer = (says?: string) => vi.stubGlobal("fetch", vi.fn(async () => new Response("{}", { headers: says ? { "x-quark-socket-auth": says } : {} })));
    const connect = (address: string) => {
      setTokenSource(async () => ({ token: "a.b-c_d", address, role: null, expires_in: 900 }));
      setRemoteConnection(conn, address);
    };
    const protocols = ["quark.v1", "bearer.a.b-c_d"];

    it("is not there on this computer", async () => {
      expect(await socketTo("/v1/events")).toEqual({ url: expect.not.stringContaining("access_token") });
    });

    it("goes as a subprotocol, never in the URL", async () => {
      answer("gateway");
      connect("https://q1.example.com/dp/dp_1");
      expect(await socketTo("/v1/events?cursor=3")).toEqual({ url: "wss://q1.example.com/dp/dp_1/v1/events?cursor=3", protocols });
      answer("core");
      connect("https://core.example.com");
      expect(await socketTo("/v1/events")).toEqual({ url: "wss://core.example.com/v1/events", protocols });
    });

    it("goes nowhere while the server can't say", async () => {
      vi.stubGlobal("fetch", vi.fn(async () => new Response("", { status: 503 })));
      connect("https://down.example.com/dp/dp_1");
      await expect(socketTo("/v1/events")).rejects.toThrow("Cannot reach the daemon");
    });

    it("goes in the URL to a Quark Cloud that reads it only there, until it is updated", async () => {
      // An older gateway passes on what the core behind it says.
      answer("core");
      connect("https://old.example.com/dp/dp_1");
      expect(await socketTo("/v1/events?cursor=3")).toEqual({ url: "wss://old.example.com/dp/dp_1/v1/events?cursor=3&access_token=a.b-c_d" });
      answer("gateway");
      await req("GET", "/v1/projects");
      expect(await socketTo("/v1/events")).toEqual({ url: "wss://old.example.com/dp/dp_1/v1/events", protocols });
    });
  });

  it("asks this computer's daemon about the app's updates while remote", () => {
    setTokenSource(async () => ({ token: "t", address: "https://dp.example.com", role: null, expires_in: 900 }));
    setRemoteConnection(conn, "https://dp.example.com");
    expect(daemonUrl()).toBe("https://dp.example.com");
    expect(localDaemonUrl()).toBe(DEFAULT_DAEMON);
  });
});

describe("requests belong to the sign-in they were made under", () => {
  const saving = () => new Response("{}", { status: 503, headers: { [SAVING_HEADER]: "1" } });

  it("does not send typed keys held by a saving snapshot under a new sign-in", async () => {
    const f = vi.fn(async () => saving());
    vi.stubGlobal("fetch", f);
    const held = daemonFetch(daemonUrl() + "/v1/terminals/t1/input", { method: "POST" }).catch((x) => x);
    await vi.waitFor(() => expect(f).toHaveBeenCalledTimes(1));
    beginSignin();
    await new Promise((r) => setTimeout(r, 1100));
    expect(await held).toBeInstanceOf(SigninMovedError);
    expect(f).toHaveBeenCalledTimes(1);
  });

  it("does not send a write held by a saving snapshot under a new sign-in", async () => {
    const f = vi.fn(async () => saving());
    vi.stubGlobal("fetch", f);
    const held = req("POST", "/v1/pull-requests/pr1:merge").catch((x) => x);
    await vi.waitFor(() => expect(f).toHaveBeenCalledTimes(1));
    beginSignin();
    await new Promise((r) => setTimeout(r, 1100));
    expect(await held).toBeInstanceOf(SigninMovedError);
    expect(f).toHaveBeenCalledTimes(1);
  });

  it("sends a write held by a saving snapshot when the sign-in is the same one", async () => {
    let n = 0;
    vi.stubGlobal("fetch", vi.fn(async () => (++n === 1 ? saving() : new Response("{}", { status: 200, headers: { "content-type": "application/json" } }))));
    const held = req("POST", "/v1/pull-requests/pr1:merge");
    await new Promise((r) => setTimeout(r, 1200));
    await expect(held).resolves.toEqual({});
  });

  it("does not retry a write refused with 401 once the sign-in has changed", async () => {
    setTokenSource(async (_c, fresh) => ({ token: fresh ? "t-new" : "t-old", address: "https://dp.example.com", role: null, expires_in: 900 }));
    setRemoteConnection(conn, "https://dp.example.com");
    let giveFresh!: (t: DataPlaneToken) => void;
    setTokenSource((_c, fresh) => fresh
      ? new Promise<DataPlaneToken>((give) => { giveFresh = give; })
      : Promise.resolve({ token: "t-old", address: "https://dp.example.com", role: null, expires_in: 900 }));
    const f = vi.fn(async () => new Response("{}", { status: 401 }));
    vi.stubGlobal("fetch", f);
    const held = daemonFetch(daemonUrl() + "/v1/pull-requests/pr1:merge", { method: "POST" }).catch((x) => x);
    await vi.waitFor(() => expect(f).toHaveBeenCalledTimes(1));
    beginSignin();
    giveFresh({ token: "t-new", address: "https://dp.example.com", role: null, expires_in: 900 });
    expect(await held).toBeInstanceOf(SigninMovedError);
    expect(f).toHaveBeenCalledTimes(1);
  });

  it("does not mark the new sign-in as ended for a late 401", async () => {
    let expired = 0;
    setAuthExpiredHandler(() => { expired++; });
    let answer!: (r: Response) => void;
    const f = vi.fn(() => new Promise<Response>((r) => { answer = r; }));
    vi.stubGlobal("fetch", f);
    const held = req("GET", "/v1/projects").catch((x) => x);
    await vi.waitFor(() => expect(f).toHaveBeenCalledTimes(1));
    beginSignin();
    answer(new Response(JSON.stringify({ error: { code: "device_signed_out" } }), { status: 401, headers: { "content-type": "application/json" } }));
    expect(await held).toBeInstanceOf(SigninMovedError);
    expect(expired).toBe(0);
  });

  it("does not act on a token refusal that arrives after the sign-in changed", async () => {
    let expired = 0;
    setAuthExpiredHandler(() => { expired++; });
    let refuse!: (e: unknown) => void;
    setTokenSource(() => new Promise((_g, r) => { refuse = r; }));
    setRemoteConnection(conn, "https://dp.example.com");
    const held = daemonFetch(daemonUrl() + "/v1/health").catch((x) => x);
    beginSignin();
    refuse("not signed in");
    expect(await held).toBeInstanceOf(SigninMovedError);
    expect(expired).toBe(0);
  });

  it("lets a request to this computer go on while a remote connection is shown", async () => {
    setTokenSource(async () => ({ token: "t", address: "https://dp.example.com", role: null, expires_in: 900 }));
    setRemoteConnection(conn, "https://dp.example.com");
    let answer!: (r: Response) => void;
    vi.stubGlobal("fetch", vi.fn(() => new Promise<Response>((r) => { answer = r; })));
    const held = localReq("GET", "/v1/update");
    beginSignin();
    answer(new Response(JSON.stringify({ state: "idle" }), { status: 200, headers: { "content-type": "application/json" } }));
    await expect(held).resolves.toEqual({ state: "idle" });
  });
});

describe("a Quark at its own address", () => {
  const at = "https://box.tail1.ts.net";
  const refusal = (code: string) => new Response(JSON.stringify({ error: { code, message: "no" } }), { status: 401 });

  it("sends this computer's sign-in, on the event stream as a subprotocol", async () => {
    setDaemonUrl(at);
    const read = vi.fn(async () => "qkd_a");
    setDeviceTokenSource(read);
    const seen: (string | null)[] = [];
    vi.stubGlobal("fetch", vi.fn(async (_u: string, init: RequestInit) => {
      seen.push(new Headers(init.headers).get("authorization"));
      return new Response("{}", { headers: { "x-quark-socket-auth": "core" } });
    }));
    await req("GET", "/v1/projects");
    await req("GET", "/v1/projects");
    expect(seen).toEqual(["Bearer qkd_a", "Bearer qkd_a"]);
    expect(read.mock.calls).toEqual([[at]]);
    expect(await socketTo("/v1/events")).toEqual({ url: "wss://box.tail1.ts.net/v1/events", protocols: ["quark.v1", "bearer.qkd_a"] });
  });

  it("picks up a sign-in made by another app, and says when a code is needed", async () => {
    setDaemonUrl(at);
    let kept: string | null = null;
    setDeviceTokenSource(async () => kept);
    const codes: (string | null)[] = [];
    setAuthExpiredHandler((code) => { codes.push(code); });
    const f = vi.fn(async (_u: string, init: RequestInit) =>
      (new Headers(init.headers).get("authorization") === "Bearer qkd_b" ? new Response("{}") : refusal("pairing_required")));
    vi.stubGlobal("fetch", f);
    const e = await req("GET", "/v1/projects").catch((x) => x);
    expect(e).toMatchObject({ status: 401, code: "pairing_required" });
    expect(f).toHaveBeenCalledTimes(1);
    expect(codes.map(needsCode)).toEqual([true]);
    kept = "qkd_b";
    await req("GET", "/v1/projects");
    expect(codes).toHaveLength(1);
  });

  it("does not keep a token read that began before the address was forgotten", async () => {
    setDaemonUrl(at);
    let give!: (t: string | null) => void;
    let calls = 0;
    setDeviceTokenSource(() => { calls++; return calls === 1 ? new Promise<string | null>((r) => { give = r; }) : Promise.resolve("qkd_fresh"); });
    const held = deviceToken(at);
    await vi.waitFor(() => expect(give).toBeDefined());
    forgetDeviceToken(at);
    give("qkd_stale");
    expect(await held).toBe("qkd_stale");
    // The stale answer was not kept: the next read asks the source again.
    expect(await deviceToken(at)).toBe("qkd_fresh");
    expect(calls).toBe(2);
  });

  it("never sends one to this computer's own quarkd", async () => {
    setDaemonUrl(DEFAULT_DAEMON);
    const read = vi.fn(async () => "qkd_a");
    setDeviceTokenSource(read);
    const f = vi.fn(async (_u: string, _init: RequestInit) => new Response("{}"));
    vi.stubGlobal("fetch", f);
    await req("GET", "/v1/projects");
    expect(read).not.toHaveBeenCalled();
    expect(new Headers(f.mock.calls[0][1].headers).has("authorization")).toBe(false);
  });
});
