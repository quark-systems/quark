import { afterEach, describe, expect, it, vi } from "vitest";

const start = vi.fn();
vi.mock("./store", () => ({ start: (...a: unknown[]) => start(...a) }));

import { handleSigninChanged, signinChangeConcerns } from "./remote";
import { daemonFetch, deviceToken, sameAddress, setDaemonUrl, setDeviceTokenSource, setRemoteConnection, DEFAULT_DAEMON } from "./api/client";

afterEach(() => {
  start.mockClear();
  setRemoteConnection(null);
  setDaemonUrl(DEFAULT_DAEMON);
  setDeviceTokenSource(null);
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function asWindow(label: string) {
  vi.stubGlobal("window", { __TAURI_INTERNALS__: { metadata: { currentWindow: { label } } } });
}

const here = { control: "https://cloud.example", daemon: "https://acme.example" };

describe("signinChangeConcerns", () => {
  it("matches a cloud change only for its control, and a pairing only for its address", () => {
    expect(signinChangeConcerns({ kind: "cloud", control: "https://cloud.example/" }, here)).toBe(true);
    expect(signinChangeConcerns({ kind: "cloud", control: "https://other.example" }, here)).toBe(false);
    expect(signinChangeConcerns({ kind: "pairing", address: "https://acme.example" }, { control: null, daemon: "https://acme.example" })).toBe(true);
    expect(signinChangeConcerns({ kind: "pairing", address: "https://other.example" }, { control: null, daemon: "https://acme.example" })).toBe(false);
    expect(signinChangeConcerns({ kind: "pairing", address: "https://acme.example" }, { control: null, daemon: "http://127.0.0.1:7380" })).toBe(false);
    expect(signinChangeConcerns({ kind: "cloud", control: "https://cloud.example" }, { control: null, daemon: "https://acme.example" })).toBe(false);
    // Capitals, a default port and a trailing slash name the same place.
    expect(signinChangeConcerns({ kind: "cloud", control: "HTTPS://Cloud.Example:443/" }, here)).toBe(true);
    expect(signinChangeConcerns({ kind: "cloud", control: "http://127.0.0.1:80" }, { control: "http://127.0.0.1", daemon: "x" })).toBe(true);
    // Host and port must not be joined without the colon: these are different places.
    expect(signinChangeConcerns({ kind: "cloud", control: "http://10.0.0.1:2345" }, { control: "http://10.0.0.12:345", daemon: "x" })).toBe(false);
    expect(sameAddress("http://10.0.0.1:2345", "http://10.0.0.1:2345")).toBe(true);
  });

  it("starts for its own connection and not for another", async () => {
    setRemoteConnection({ control: "https://cloud.example", dataPlane: "dp_1" });
    handleSigninChanged({ kind: "cloud", control: "https://cloud.example", source: "window-2" });
    await vi.waitFor(() => expect(start).toHaveBeenCalledTimes(1));
    handleSigninChanged({ kind: "cloud", control: "https://other.example", source: "window-2" });
    handleSigninChanged({ kind: "pairing", address: "https://other.example", source: "window-2" });
    await new Promise((r) => setTimeout(r, 10));
    expect(start).toHaveBeenCalledTimes(1);
  });

  it("starts once for a pairing on the shown address", async () => {
    setDaemonUrl("https://box.example");
    handleSigninChanged({ kind: "pairing", address: "https://box.example", source: "window-2" });
    await vi.waitFor(() => expect(start).toHaveBeenCalledTimes(1));
  });

  it("skips the event from its own window, whatever its connection", async () => {
    setRemoteConnection({ control: "https://cloud.example", dataPlane: "dp_1" });
    asWindow("main");
    handleSigninChanged({ kind: "cloud", control: "https://cloud.example", source: "main" });
    await new Promise((r) => setTimeout(r, 10));
    expect(start).not.toHaveBeenCalled();
    handleSigninChanged({ kind: "cloud", control: "https://cloud.example", source: "window-2" });
    await vi.waitFor(() => expect(start).toHaveBeenCalledTimes(1));
  });

  it("forgets a pairing's cached device token in every window, then starts only the concerned one", async () => {
    const ADDR = "https://box.example";
    let token = "qkd_old";
    let reads = 0;
    setDeviceTokenSource(async () => { reads++; return token; });
    // This window had read the old token, and shows another address.
    setDaemonUrl("https://elsewhere.example");
    await expect(deviceToken(ADDR)).resolves.toBe("qkd_old");
    expect(reads).toBe(1);
    token = "qkd_new";
    handleSigninChanged({ kind: "pairing", address: ADDR, source: "window-2" });
    // The cache was dropped, so the next read asks the shell again and gets the new one.
    await expect(deviceToken(ADDR)).resolves.toBe("qkd_new");
    expect(reads).toBe(2);
    // And a request from here, now showing that address, carries the new one.
    setDaemonUrl(ADDR);
    const fetchMock = vi.fn(async () => new Response("[]", { status: 200, headers: { "content-type": "application/json" } }));
    vi.stubGlobal("fetch", fetchMock);
    await daemonFetch(`${ADDR}/v1/projects`);
    const sent = new Headers((fetchMock.mock.calls[0] as unknown as [string, RequestInit])[1]?.headers).get("authorization");
    expect(sent).toBe("Bearer qkd_new");
    expect(start).not.toHaveBeenCalled();
  });
});
