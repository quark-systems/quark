import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

class MemStorage {
  m = new Map<string, string>();
  getItem(k: string) { return this.m.has(k) ? this.m.get(k)! : null; }
  setItem(k: string, v: string) { this.m.set(k, String(v)); }
  removeItem(k: string) { this.m.delete(k); }
  clear() { this.m.clear(); }
  key(i: number) { return [...this.m.keys()][i] ?? null; }
  get length() { return this.m.size; }
}

function stubStorage(seed: Record<string, string> = {}) {
  const s = new MemStorage();
  for (const [k, v] of Object.entries(seed)) s.setItem(k, v);
  // Object.keys(localStorage) lists stored keys in browsers; mirror that.
  const proxy = new Proxy(s, { ownKeys: (t) => [...t.m.keys()], getOwnPropertyDescriptor: (t, k) => (typeof k === "string" && t.m.has(k) ? { enumerable: true, configurable: true, value: t.m.get(k) } : undefined) });
  vi.stubGlobal("localStorage", proxy);
  return s;
}

describe("connections", () => {
  beforeEach(() => { vi.resetModules(); });
  afterEach(() => { vi.unstubAllGlobals(); });

  it("moves state written before scopes under the current connection, once", async () => {
    const s = stubStorage({ "quark.draft.project:p1": "hello", "quark.projectPanel": "{}", "quark.theme": "dark" });
    const { scopedKey } = await import("./connections");
    expect(s.getItem("quark.c.local.draft.project:p1")).toBe("hello");
    expect(s.getItem("quark.draft.project:p1")).toBeNull();
    expect(s.getItem("quark.c.local.projectPanel")).toBe("{}");
    expect(s.getItem("quark.theme")).toBe("dark");
    expect(scopedKey("x")).toBe("quark.c.local.x");
  });

  it("keeps each connection's drafts apart and lists the connections used", async () => {
    stubStorage();
    const client = await import("./api/client");
    const { listConnections, initConnections } = await import("./connections");
    const { readDraft, writeDraft } = await import("./drafts");
    initConnections();
    writeDraft("project:p1", "local text");
    client.setRemoteConnection({ control: "https://cloud.example", dataPlane: "dp1", name: "Team" }, "https://dp1.example");
    expect(client.connectionId()).toBe("cloud:https://cloud.example|dp1");
    expect(readDraft("project:p1")).toBe("");
    writeDraft("project:p1", "cluster text");
    client.setRemoteConnection(null);
    expect(readDraft("project:p1")).toBe("local text");
    expect(listConnections().map((c) => c.id).sort()).toEqual(["cloud:https://cloud.example|dp1", "local"]);
    expect(listConnections().find((c) => c.kind === "cloud")?.name).toBe("Team");
  });

  it("forgets a connection with its state", async () => {
    const s = stubStorage();
    const client = await import("./api/client");
    const { forgetConnection, initConnections, listConnections, scopedKey } = await import("./connections");
    initConnections();
    client.setRemoteConnection({ control: "https://cloud.example", dataPlane: "dp1" }, "https://dp1.example");
    const id = client.connectionId();
    s.setItem(scopedKey("draft.x"), "t");
    client.setRemoteConnection(null);
    forgetConnection(id);
    expect(listConnections().map((c) => c.id)).toEqual(["local"]);
    expect(s.getItem(scopedKey("draft.x", id))).toBeNull();
  });

  it("in the desktop app, always lists this computer, even when only a Cluster was used", async () => {
    stubStorage({ "quark.connections": JSON.stringify([
      { id: "cloud:https://cp|dp1", kind: "cloud", name: "pilot", address: "https://dp1", control: "https://cp", cluster: "dp1", last_used: "2026-12-10T00:00:00Z" },
    ]) });
    vi.stubGlobal("window", { __TAURI_INTERNALS__: { invoke: async () => null } });
    const { listConnections } = await import("./connections");
    expect(listConnections().map((c) => c.id)).toEqual(["local", "cloud:https://cp|dp1"]);
  });

  it("in the desktop app, shares the list with QuarkBar through the shell", async () => {
    stubStorage();
    const shared = [{ id: "cloud:https://cp|dp1", kind: "cloud", name: "pilot", address: "https://pilot", control: "https://cp", cluster: "dp1",
      last_used: "2026-12-09T00:00:00Z", state: { signed_in: true } }];
    const calls: [string, Record<string, unknown> | undefined][] = [];
    const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      calls.push([cmd, args]);
      return cmd === "connections_list" ? shared : null;
    });
    vi.stubGlobal("window", { __TAURI_INTERNALS__: { invoke }, addEventListener: () => {} });
    vi.doMock("@tauri-apps/api/event", () => ({ listen: async () => () => {} }));
    const { initConnections, listConnections, onConnectionsChanged, reportConnectionState } = await import("./connections");
    const seen = vi.fn();
    onConnectionsChanged(seen);
    initConnections();
    await vi.waitFor(() => expect(calls.some(([c]) => c === "connections_upsert")).toBe(true));
    // QuarkBar's Cluster is listed beside this window's own connection, which was added to the shared list.
    expect(listConnections().map((c) => c.id).sort()).toEqual(["cloud:https://cp|dp1", "local"]);
    expect(calls.find(([c]) => c === "connections_upsert")![1]).toMatchObject({ connection: { id: "local", kind: "local" } });
    expect(seen).toHaveBeenCalled();
    // What this window sees is shared once, not on every repeat.
    reportConnectionState({ asleep: true });
    reportConnectionState({ asleep: true });
    expect(calls.filter(([c]) => c === "connections_set_state")).toHaveLength(1);
    expect(listConnections().find((c) => c.id === "local")?.state?.asleep).toBe(true);
  });

  it("switches a window between a daemon and a Cluster, and lists a Quark Cloud's Clusters", async () => {
    stubStorage();
    const client = await import("./api/client");
    const { initConnections, listConnections, rememberClusters, switchTo } = await import("./connections");
    initConnections();
    rememberClusters("https://cp.example/", [{ id: "dp1", name: "pilot", address: "https://pilot.example" }]);
    const pilot = listConnections().find((c) => c.id === "cloud:https://cp.example|dp1")!;
    expect(pilot).toMatchObject({ kind: "cloud", name: "pilot", control: "https://cp.example", cluster: "dp1" });
    switchTo(pilot);
    expect(client.connectionId()).toBe("cloud:https://cp.example|dp1");
    expect(client.daemonUrl()).toBe("https://pilot.example");
    switchTo(listConnections().find((c) => c.id === "local")!);
    expect(client.connectionId()).toBe("local");
    expect(client.remoteConnection()).toBeNull();
  });

  it("a window opened on a connection keeps it to itself", async () => {
    const s = stubStorage({
      "quark.daemon": "http://127.0.0.1:7380",
      "quark.connections": JSON.stringify([{ id: "cloud:https://cp|dp1", kind: "cloud", name: "pilot", address: "https://pilot", control: "https://cp", cluster: "dp1", last_used: "x" }]),
    });
    const session = new MemStorage();
    vi.stubGlobal("sessionStorage", session);
    vi.stubGlobal("location", { search: "?connection=" + encodeURIComponent("cloud:https://cp|dp1"), hash: "", origin: "app://" });
    const client = await import("./api/client");
    expect(client.windowHasOwnConnection()).toBe(true);
    expect(client.connectionId()).toBe("cloud:https://cp|dp1");
    client.setRemoteConnection(null);
    client.setDaemonUrl("http://10.0.0.2:7380");
    // The main window's (and the next launch's) connection is untouched.
    expect(s.getItem("quark.daemon")).toBe("http://127.0.0.1:7380");
    expect(JSON.parse(session.getItem("quark.window.connection")!)).toEqual({ daemon: "http://10.0.0.2:7380", remote: null });
  });

  it("a window opened on a Cluster this page has not listed yet still reaches it", async () => {
    stubStorage();
    vi.stubGlobal("sessionStorage", new MemStorage());
    vi.stubGlobal("location", { search: "?connection=" + encodeURIComponent("cloud:https://cp.example|dp9"), hash: "", origin: "app://" });
    const client = await import("./api/client");
    expect(client.remoteConnection()).toEqual({ control: "https://cp.example", dataPlane: "dp9" });
    expect(client.connectionId()).toBe("cloud:https://cp.example|dp9");
  });

  it("lists this computer first, then Quark Cloud, then other addresses, in an order that using them does not change", async () => {
    stubStorage({ "quark.connections": JSON.stringify([
      { id: "daemon:http://127.0.0.1:7390", kind: "local", name: "Dev build", custom_name: "Dev build", address: "http://127.0.0.1:7390", last_used: "9" },
      { id: "cloud:https://cp|b", kind: "cloud", name: "beta", address: "", control: "https://cp", cluster: "b", last_used: "8" },
      { id: "cloud:https://cp|a", kind: "cloud", name: "alpha", address: "", control: "https://cp", cluster: "a", last_used: "" },
      { id: "local", kind: "local", name: "This Mac", address: "http://127.0.0.1:7380", last_used: "1" },
    ]) });
    const { listConnections, rememberConnection } = await import("./connections");
    const names = () => listConnections().map((c) => c.name);
    expect(names()).toEqual(["This computer", "alpha", "beta", "Dev build"]);
    rememberConnection({ ...listConnections()[3], last_used: "99" });
    expect(names()).toEqual(["This computer", "alpha", "beta", "Dev build"]);
  });

  it("a name the person gave stays when the connection is used or its Quark Cloud lists it again, and clearing it restores its own", async () => {
    stubStorage();
    const { listConnections, rememberClusters, rememberConnection, renameConnection, switchTo } = await import("./connections");
    const dp = { id: "dp1", name: "Leo's runtime", address: "https://dp1.example" };
    const [c] = rememberClusters("https://cp.example/", [dp]);
    const named = renameConnection(c, " Acme ");
    expect(named.name).toBe("Acme");
    switchTo(named);
    rememberConnection();
    rememberClusters("https://cp.example", [{ ...dp, name: "Leo's new runtime" }]);
    const now = () => listConnections().find((x) => x.id === c.id)!;
    expect(now().name).toBe("Acme");
    renameConnection(now(), "");
    expect(now().name).toBe("Leo's new runtime");
  });

  it("another address keeps its name, drafts and place at start when it moves, and the window follows", async () => {
    const s = stubStorage();
    const client = await import("./api/client");
    const { addAddress, changeAddress, launchChoice, listConnections, scopedKey, setLaunchChoice, switchTo } = await import("./connections");
    const c = addAddress("http://127.0.0.1:7390", "Dev build");
    switchTo(c);
    s.setItem(scopedKey("draft.p1", c.id), "hello");
    setLaunchChoice(c.id);
    const next = changeAddress(c, "http://127.0.0.1:7391");
    expect(next).toMatchObject({ id: "daemon:http://127.0.0.1:7391", name: "Dev build" });
    expect(listConnections().filter((x) => x.id.startsWith("daemon:")).map((x) => x.id)).toEqual([next.id]);
    expect(s.getItem(scopedKey("draft.p1", next.id))).toBe("hello");
    expect(s.getItem(scopedKey("draft.p1", c.id))).toBeNull();
    expect(launchChoice()).toBe(next.id);
    expect(client.daemonUrl()).toBe("http://127.0.0.1:7391");
  });

  it("reads a typed address, and refuses plain http away from this computer", async () => {
    stubStorage();
    const { parseAddress } = await import("./connections");
    expect(parseAddress(" https://quark.example.com/ ")).toEqual({ address: "https://quark.example.com" });
    expect(parseAddress("quark.example.com/dp/1/")).toEqual({ address: "https://quark.example.com/dp/1" });
    expect(parseAddress("127.0.0.1:7390")).toEqual({ address: "http://127.0.0.1:7390" });
    expect(parseAddress("http://quark.localhost:8091")).toEqual({ address: "http://quark.localhost:8091" });
    for (const bad of ["", "http://quark.example.com", "ftp://quark.example.com", "https://"]) expect(parseAddress(bad)).toHaveProperty("problem");
  });

  it("takes plain http for a Tailscale machine's full name, but not for Quark Cloud or a lookalike", async () => {
    stubStorage();
    const { parseAddress } = await import("./connections");
    expect(parseAddress("http://box.tail1234.ts.net:7381/")).toEqual({ address: "http://box.tail1234.ts.net:7381" });
    expect(parseAddress("HTTP://Box.Tail1234.TS.NET")).toEqual({ address: "http://box.tail1234.ts.net" });
    expect(parseAddress("http://box.tail1234.ts.net", "cloud")).toHaveProperty("problem");
    for (const bad of ["http://ts.net", "http://tail1234.ts.net", "http://box.tail1234.ts.net.evil.com", "http://boxts.net", "http://box", "http://100.100.1.2:7381"]) {
      expect(parseAddress(bad)).toHaveProperty("problem");
    }
  });

  it("checking a connection says how it is and never moves the window", async () => {
    stubStorage();
    const client = await import("./api/client");
    const { checkConnection, listConnections, rememberClusters } = await import("./connections");
    const [c] = rememberClusters("https://cp.example", [{ id: "dp1", name: "Acme", address: null }]);
    const answer = (status: number, body: unknown, headers = {}) => vi.stubGlobal("fetch", vi.fn(async () =>
      new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", ...headers } })));
    const state = () => listConnections().find((x) => x.id === c.id)!.state;

    client.setTokenSource(async () => ({ token: "t", address: "https://dp1.example/", role: null, expires_in: 900 }));
    answer(200, { version: "0.6.0", api_version: 1 });
    expect(await checkConnection(c)).toEqual({ state: "ok", version: "0.6.0", mismatch: null });
    expect((fetch as any).mock.calls[0]).toEqual(["https://dp1.example/v1/health", { headers: expect.objectContaining({ authorization: "Bearer t" }) }]);
    answer(503, {}, { [client.ASLEEP_HEADER]: "1" });
    expect((await checkConnection(c)).state).toBe("asleep");
    expect(state()).toMatchObject({ asleep: true, signed_in: true });
    client.setTokenSource(async () => { throw "not signed in to this Quark Cloud"; });
    expect((await checkConnection(c)).state).toBe("signed_out");
    expect(state()).toMatchObject({ signed_in: false });
    vi.stubGlobal("fetch", vi.fn(async () => { throw new TypeError("Load failed"); }));
    expect(await checkConnection({ id: "daemon:http://127.0.0.1:9", kind: "local", name: "", address: "http://127.0.0.1:9", last_used: "" }))
      .toEqual({ state: "down", detail: "Nothing answered" });
    expect(client.connectionId()).toBe("local");
  });

  const mainWindow = () => vi.stubGlobal("window", {
    addEventListener: () => {}, __TAURI_INTERNALS__: { invoke: async () => null, metadata: { currentWindow: { label: "main" } } },
  });

  it("the main window opens on the connection chosen for when Quark starts, once per launch", async () => {
    const s = stubStorage({ "quark.launch": "local", "quark.daemon": "https://dp1.example", "quark.remote": JSON.stringify({ control: "https://cp", dataPlane: "dp1" }) });
    vi.stubGlobal("sessionStorage", new MemStorage());
    vi.stubGlobal("location", { search: "", hash: "", origin: "app://" });
    mainWindow();
    let client = await import("./api/client");
    expect(client.connectionId()).toBe("local");
    // Switched since, then reloaded: the window stays where it was.
    client.setRemoteConnection({ control: "https://cp", dataPlane: "dp1" }, "https://dp1.example");
    vi.resetModules();
    client = await import("./api/client");
    expect(client.connectionId()).toBe("cloud:https://cp|dp1");
    expect(s.getItem("quark.launch")).toBe("local");
  });

  it("the switcher ticks the window's connection, offers a window for each, and picks only another one", async () => {
    stubStorage();
    const { switcherGroups } = await import("./shell/ConnectionSwitcher");
    const { lastSeen } = await import("./shell/connectionStatus");
    const list = [
      { id: "local", kind: "local", name: "This computer", address: "http://127.0.0.1:7380", last_used: "3", state: { projects: 1 } },
      { id: "cloud:https://cp|a", kind: "cloud", name: "alpha", address: "", control: "https://cp", cluster: "a", last_used: "", state: { asleep: true } },
      { id: "cloud:https://cp|b", kind: "cloud", name: "beta", address: "", control: "https://cp", cluster: "b", last_used: "", state: { signed_in: false, asleep: true } },
    ] as any[];
    const shown = list.map((c, i) => ({ c, current: i === 0, status: lastSeen(c) }));
    expect(shown.map((x) => x.status.word)).toEqual(["1 project", "Asleep", "Signed out"]);
    const picked: string[] = [], opened: string[] = [];
    const acts = { pick: (c: any) => picked.push(c.id), add: () => {}, manage: () => {} };
    const rows = (switcherGroups(shown, { ...acts, newWindow: (c) => opened.push(c.id) }, "⌘")[0] as any).actions;
    expect(rows.map((a: any) => [a.label, a.current, a.detail.props.keys])).toEqual([["This computer", true, "⌘1"], ["alpha", false, "⌘2"], ["beta", false, "⌘3"]]);
    rows[0].onSelect(); rows[1].onSelect(); rows[2].aside.onSelect();
    expect([picked, opened]).toEqual([["cloud:https://cp|a"], ["cloud:https://cp|b"]]);
    // No windows of its own outside the desktop app.
    expect((switcherGroups(shown, acts)[0] as any).actions[0].aside).toBeUndefined();
  });
});
