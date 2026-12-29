// The shell tells every window when a sign-in or pairing changes. A window
// whose connection it concerns starts afresh, the window that did it starts
// exactly once through its own caller, and a window on another connection
// does nothing. The shell is faked here: invoke answers and event delivery,
// with the calling window named in the event, as the Rust side would.
import { expect, test, type Page } from "@playwright/test";

const CLOUD = "https://cloud.quark.example";
const ACME = "https://acme.quark.example";
const HERE = "http://127.0.0.1:7392";
const OTHER = "http://127.0.0.1:7393";
const acme = { id: `cloud:${CLOUD}|dp_1`, kind: "cloud", name: "Acme", custom_name: "Acme", own_name: "Leo's runtime", address: ACME, control: CLOUD, cluster: "dp_1", last_used: "2026-12-01T00:00:00Z", state: { signed_in: true, projects: 2 } };
const hereConn = { id: `daemon:${HERE}`, kind: "local", name: "This computer", custom_name: "", address: HERE, last_used: "" };

async function fakeShell(page: Page, label: string) {
  await page.addInitScript(({ label, acme, hereConn, control }) => {
    const w = window as any;
    if (!sessionStorage.getItem("seeded")) {
      sessionStorage.setItem("seeded", "1");
      localStorage.setItem("quark.connections", JSON.stringify([acme, hereConn]));
    }
    w.calls = [] as any[];
    // The shell is shared: sign-in state lives in localStorage, not per page.
    const getSignedOut = () => localStorage.getItem("fake.signedOut") === "1";
    const setSignedOut = (v: boolean) => localStorage.setItem("fake.signedOut", v ? "1" : "0");
    const getPairTokens = () => JSON.parse(localStorage.getItem("fake.pairTokens") ?? "{}") as Record<string, string>;
    const setPairToken = (address: string, token?: string) => { const t = getPairTokens(); if (token) t[address] = token; else delete t[address]; localStorage.setItem("fake.pairTokens", JSON.stringify(t)); };
    w.listeners = [] as { event: string; cb: (e: any) => void }[];
    const cbs = new Map<number, (e: any) => void>();
    let nextId = 1;
    const emit = (payload: any) => { setTimeout(() => { try { const p = (window as any).__shellEmit?.(payload); if (p) p.catch((e: unknown) => { (window as any).__emitError = String(e); }); } catch (e) { (window as any).__emitError = String(e); } }, 0); };
    const answers: Record<string, (a: any) => unknown> = {
      remote_sign_in: () => { setSignedOut(false); emit({ kind: "cloud", control, address: null, source: label }); return { user: { login: "leo", name: "Leo Marsh" }, orgs: [] }; },
      remote_sign_out: () => { setSignedOut(true); emit({ kind: "cloud", control, address: null, source: label }); return null; },
      remote_me: () => { if (getSignedOut()) throw "not signed in to this Quark Cloud"; return { user: { login: "leo", name: "Leo Marsh" } }; },
      remote_data_planes: () => [{ org: { id: "org_1", name: "Acme Robotics", role: "admin" }, data_plane: { id: "dp_1", name: "Leo's runtime", region: "us-west-2", status: "active", address: "https://acme.quark.example" } }],
      remote_token: () => { if (getSignedOut()) throw "not signed in to this Quark Cloud"; return { token: "t", address: "https://acme.quark.example", role: "admin", expires_in: 900 }; },
      pairing_pair: (a: any) => { setPairToken(a.address, "qkd_new"); void (window as any).__markPaired?.(); emit({ kind: "pairing", control: null, address: a.address, source: label }); return "qkd_new"; },
      pairing_token: (a: any) => getPairTokens()[a.address] ?? null,
      pairing_sign_out: (a: any) => { setPairToken(a.address); emit({ kind: "pairing", control: null, address: a.address, source: label }); return null; },
      connections_list: () => JSON.parse(localStorage.getItem("quark.connections") ?? "[]"),
      "plugin:event|listen": (a: any) => { w.listeners.push({ event: a.event, cb: cbs.get(a.handler)! }); return 1; },
      "plugin:event|unlisten": () => null,
    };
    w.__TAURI_INTERNALS__ = {
      invoke: async (cmd: string, args: any) => { w.calls.push([cmd, args]); return cmd in answers ? answers[cmd](args) : null; },
      transformCallback: (cb: (e: any) => void) => { const id = nextId++; cbs.set(id, cb); return id; },
      metadata: { currentWindow: { label }, currentWebview: { label, windowLabel: label } },
    };
    w.__emitSigninChanged = (payload: any) => {
      for (const l of w.listeners.filter((x) => x.event === "signin-changed")) l.cb({ event: "signin-changed", payload, id: 1 });
    };
  }, { label, acme, hereConn, control: CLOUD });
}

const waitForListeners = (page: Page) => page.waitForFunction(() => (window as any).listeners?.some((l: any) => l.event === "signin-changed"));

/** How many new-sign-in starts this page has done: `start()` raises signinEpoch only for those. */
const epoch = (page: Page) => page.evaluate(() => (window as any).__quark.getState().signinEpoch as number);

/** Serves a Cloud data plane so a cloud window really connects before any event. */
async function serveAcme(page: Page) {
  await page.route(`${ACME}/v1/**`, async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path === "/v1/health") return route.fulfill({ json: { status: "ok", version: "0.5.0", engine: "mock", last_seq: 0, capabilities: {} } });
    if (path === "/v1/preferences" || path === "/v1/collections") return route.fulfill({ status: 404 });
    return route.fulfill({ headers: { "content-type": "application/json" }, body: route.request().method() === "GET" ? "[]" : "{}" });
  });
  await page.routeWebSocket(/\/v1\/events/, () => { /* hold the stream open */ });
}

test("signing out and signing in again in one window starts the other once, the doer once, another connection never", async ({ context }) => {
  // The shell's emit reaches every window, including the caller's (source skips it).
  await context.exposeBinding("__shellEmit", async ({ page }, payload: any) => {
    for (const p of context.pages()) await p.evaluate((pl) => (window as any).__emitSigninChanged?.(pl), payload);
  });
  const doer = await context.newPage();
  const other = await context.newPage();
  const third = await context.newPage();
  await fakeShell(doer, "main");
  await fakeShell(other, "window-2");
  await fakeShell(third, "window-3");
  await serveAcme(doer);
  await serveAcme(other);
  await doer.goto(`/?connection=cloud:${CLOUD}|dp_1#/connections/${encodeURIComponent(acme.id)}`);
  await other.goto(`/?connection=cloud:${CLOUD}|dp_1#/`);
  await third.goto(`/?daemon=${HERE}#/`);
  await expect(doer.getByTestId("connection")).toHaveText("connected");
  await expect(other.getByTestId("connection")).toHaveText("connected");
  await expect(third.getByTestId("connection")).toHaveText("connected");
  await Promise.all([waitForListeners(doer), waitForListeners(other), waitForListeners(third)]);
  const before = { d: await epoch(doer), o: await epoch(other), t: await epoch(third) };

  // Sign out through the connection's page.
  await expect(doer.getByTestId("connection-sign-out")).toBeVisible();
  await doer.getByTestId("connection-sign-out").click();
  await expect.poll(() => epoch(other)).toBe(before.o + 1);
  await expect.poll(() => epoch(doer)).toBe(before.d + 1);
  await doer.waitForTimeout(1000);
  expect(await epoch(doer)).toBe(before.d + 1);
  expect(await epoch(other)).toBe(before.o + 1);
  expect(await epoch(third)).toBe(before.t);

  // Sign in again through the same page.
  await expect(doer.getByTestId("connection-sign-in")).toBeVisible();
  const mid = { d: await epoch(doer), o: await epoch(other), t: await epoch(third) };
  await doer.getByTestId("connection-sign-in").click();
  await expect.poll(() => epoch(other)).toBe(mid.o + 1);
  await expect.poll(() => epoch(doer)).toBe(mid.d + 1);
  await doer.waitForTimeout(1000);
  expect(await epoch(doer)).toBe(mid.d + 1);
  expect(await epoch(other)).toBe(mid.o + 1);
  expect(await epoch(third)).toBe(mid.t);
});

test("pairing with a code in one window starts the window showing it once, the doer once, another connection never", async ({ context }) => {
  let paired = false;
  await context.exposeBinding("__markPaired", async () => { paired = true; });
  await context.exposeBinding("__shellEmit", async ({ page }, payload: any) => {
    for (const p of context.pages()) await p.evaluate((pl) => (window as any).__emitSigninChanged?.(pl), payload);
  });
  const doer = await context.newPage();
  const other = await context.newPage();
  const third = await context.newPage();
  await fakeShell(doer, "main");
  await fakeShell(other, "window-2");
  await fakeShell(third, "window-3");
  // Until paired, the Quark at HERE asks for a code.
  for (const page of [doer, other]) {
    await page.route(`${HERE}/v1/**`, async (route) => {
      if (!paired) return route.fulfill({ status: 401, json: { error: { code: "pairing_required", message: "pair it" } } });
      const path = new URL(route.request().url()).pathname;
      if (path === "/v1/health") return route.fulfill({ json: { status: "ok", version: "0.5.0", engine: "mock", last_seq: 0, capabilities: {} } });
      if (path === "/v1/preferences" || path === "/v1/collections") return route.fulfill({ status: 404 });
      return route.fulfill({ headers: { "content-type": "application/json" }, body: route.request().method() === "GET" ? "[]" : "{}" });
    });
    await page.routeWebSocket(/\/v1\/events/, () => { /* hold the stream open */ });
  }
  await third.route(`${OTHER}/v1/health`, (r) => r.fulfill({ json: { status: "ok", version: "0.5.0", engine: "mock", last_seq: 0, capabilities: {} }, headers: { "access-control-allow-origin": "*" } }));
  await third.routeWebSocket(/\/v1\/events/, () => { /* hold the stream open */ });
  await doer.goto(`/?daemon=${HERE}#/`);
  await other.goto(`/?daemon=${HERE}#/`);
  await third.goto(`/?daemon=${OTHER}#/`);
  await expect(doer.getByTestId("enter-code")).toBeVisible();
  await expect(other.getByTestId("enter-code")).toBeVisible();
  await expect(third.getByTestId("connection")).toHaveText("connected");
  await Promise.all([waitForListeners(doer), waitForListeners(other), waitForListeners(third)]);
  const before = { d: await epoch(doer), o: await epoch(other), t: await epoch(third) };
  const otherTokenReads = await other.evaluate(() => (window as any).calls.filter((x: any) => x[0] === "pairing_token").length);

  // Pair with a code through the sign-in screen.
  const ask = doer.getByTestId("enter-code");
  await expect(ask).toBeVisible();
  await ask.getByTestId("pair-code").fill("BCDF-GHJK");
  await ask.getByTestId("pair-submit").click();
  await expect(ask).toHaveCount(0);
  await expect(doer.getByTestId("connection")).toHaveText("connected");
  await expect.poll(() => epoch(other)).toBe(before.o + 1);
  await expect.poll(() => epoch(doer)).toBe(before.d + 1);
  // The other window asked the shell for its token again, and got the new one.
  await expect.poll(async () => (await other.evaluate(() => (window as any).calls.filter((x: any) => x[0] === "pairing_token").length))).toBeGreaterThan(otherTokenReads);
  await doer.waitForTimeout(1000);
  expect(await epoch(doer)).toBe(before.d + 1);
  expect(await epoch(other)).toBe(before.o + 1);
  expect(await epoch(third)).toBe(before.t);
});
