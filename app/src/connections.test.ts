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
});
