// A hosted page (/dp/<id>/ style, same origin as its daemon) reloads when the
// browser's cookie comes to belong to another sign-in, and stays put when it
// does not. The session id is the only thing compared; the check runs at load,
// on focus/visibility, and before reconnects, never while idle.
import { expect, test, type Page } from "@playwright/test";

const ORIGIN = "http://127.0.0.1:1421";
const DAEMON = "http://127.0.0.1:7392";
const CORS = { "access-control-allow-origin": "*", "access-control-allow-methods": "*", "access-control-allow-headers": "*" };

interface Flags { person: "Alice" | "Bob"; sessionFail: boolean; sessionStatus: number; holdSetup: boolean; setupCalls: number; sessionCalls: number; sessionAnswered: number; delaySecondSession: boolean; changed: boolean; afterChange: string[] }
const freshFlags = (): Flags => ({ person: "Alice", sessionFail: false, sessionStatus: 200, holdSetup: false, setupCalls: 0, sessionCalls: 0, sessionAnswered: 0, delaySecondSession: false, changed: false, afterChange: [] });

/** How many new-sign-in starts this page has done: `start()` raises signinEpoch only for those. */
const epoch = (page: Page) => page.evaluate(() => (window as any).__quark.getState().signinEpoch as number);

/** Serves the app as a hosted page, with a daemon at the same origin. */
async function installHosted(page: Page, f: Flags) {
  let releaseHeld: (() => void) | null = null;
  page.exposeFunction("__releaseHeldSetup", () => releaseHeld?.());
  await page.route(`${ORIGIN}/v1/**`, async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/v1/health") {
      return route.fulfill({ json: { status: "ok", version: "0.5.0", engine: "mock", last_seq: 0, capabilities: {} } });
    }
    if (url.pathname === "/v1/setup") {
      f.setupCalls++;
      const body = { ready: true, checks: [{ id: "git", title: "git", required: true, why: "Repos", status: "ok", detail: `Zebra${f.person}` }] };
      if (f.changed) f.afterChange.push(f.person);
      if (f.holdSetup) {
        f.holdSetup = false;
        await new Promise<void>((resolve) => { releaseHeld = () => resolve(); });
        try { return route.fulfill({ json: body }); } catch { return; }
      }
      return route.fulfill({ json: body });
    }
    if (url.pathname === "/v1/projects") return route.fulfill({ json: [{ id: "quark", name: "Quark", created_at: "2026-12-01T00:00:00Z", updated_at: "2026-12-01T00:00:00Z" }] });
    if (url.pathname === "/v1/projects/quark") return route.fulfill({ json: { id: "quark", name: "Quark", created_at: "2026-12-01T00:00:00Z", updated_at: "2026-12-01T00:00:00Z" } });
    if (url.pathname.endsWith("/persona")) return route.fulfill({ json: { project_id: "quark", persona: { id: "test", name: "Test", builtin: false, address: null, voice: "", vocabulary: [], roles: { coordinator: "coordinator" }, ui_labels: {} }, project_override: null, default: "plain", fallback: null } });
    if (url.pathname.endsWith("/context")) return route.fulfill({ json: { coordinator_id: "quark", compaction: { auto: false }, compacting: "idle" } });
    if (url.pathname === "/v1/personas") return route.fulfill({ json: { packs: [], default: "plain" } });
    if (url.pathname === "/v1/preferences" || url.pathname === "/v1/collections") return route.fulfill({ status: 404 });
    return route.fulfill({ headers: { "content-type": "application/json" }, body: route.request().method() === "GET" ? "[]" : "{}" });
  });
  // Registered after the generic handler, so it wins over it.
  await page.route(`${ORIGIN}/v1/auth/web/session`, async (route) => {
    f.sessionCalls++;
    const callNo = f.sessionCalls;
    const answer = async (status: number, person: string) => {
      try {
        if (status !== 200) await route.fulfill({ status, json: { error: { code: "unavailable" } } });
        else await route.fulfill({ json: { access_token: "tok", expires_in: 900, session: `s-${person.toLowerCase()}` } });
      } catch { return; }
      // Counted only once the answer has been sent, not when it was fixed.
      f.sessionAnswered++;
    };
    if (f.delaySecondSession && callNo === 2) {
      // Fix this answer as it arrives, before the test changes the stand-in:
      // it belongs to the sign-in the page already loaded under.
      const status = f.sessionFail || f.sessionStatus !== 200 ? (f.sessionFail ? 503 : f.sessionStatus) : 200;
      const person = f.person;
      await new Promise((r) => setTimeout(r, 700));
      return answer(status, person);
    }
    const status = f.sessionFail || f.sessionStatus !== 200 ? (f.sessionFail ? 503 : f.sessionStatus) : 200;
    return answer(status, f.person);
  });
  await page.routeWebSocket(/\/v1\/events/, () => { /* hold the stream open */ });
  await page.route(`${ORIGIN}/`, async (route) => {
    const res = await route.fetch();
    return route.fulfill({ response: res, body: (await res.text()).replace("<head>", '<head><meta name="quark-hosted" content="1">') });
  });
}

test("a hosted page reloads when another sign-in takes the cookie, and a page on another connection stays", async ({ context }) => {
  const f = freshFlags();
  const page = await context.newPage();
  await installHosted(page, f);
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");

  // A page on a different (demo-daemon) connection: its own sign-in is Alice too.
  const other = await context.newPage();
  await other.route(`${DAEMON}/v1/**`, async (r) => {
    const path = new URL(r.request().url()).pathname;
    if (path === "/v1/health") {
      // The mock's own answer, with only capabilities changed: its true
      // `last_seq` is the cursor the page starts from.
      try {
        const real = await (await r.fetch()).json();
        return r.fulfill({ headers: { "content-type": "application/json" }, body: JSON.stringify({ ...real, capabilities: { pairing: true } }) });
      } catch { return r.abort(); }
    }
    if (path === "/v1/setup") return r.fulfill({ json: { ready: true, checks: [{ id: "git", title: "git", required: true, why: "Repos", status: "ok", detail: "ZebraAlice" }] } });
    return r.fulfill({ headers: { "content-type": "application/json" }, body: r.request().method() === "GET" ? "[]" : "{}" });
  });
  await other.goto(`/?daemon=${DAEMON}#/setup`);
  await expect(other.getByTestId("setup")).toContainText("ZebraAlice");
  const setupsBefore = f.setupCalls;

  await page.evaluate(() => { (window as any).__oldPageMarker = "AliceEraZebra"; });
  await expect.poll(() => f.sessionAnswered).toBeGreaterThanOrEqual(2);
  f.person = "Bob";
  f.changed = true;
  await page.bringToFront();
  // Headless bringToFront does not deliver focus, so raise the events the way a tab switch does.
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  await expect(page.getByTestId("setup")).toContainText("ZebraBob");
  await expect.poll(() => f.setupCalls).toBeGreaterThan(setupsBefore);
  // The old page is gone: its marker is gone with it, and every setup asked
  // after the change was answered for Bob, none for Alice.
  await expect.poll(() => page.evaluate(() => (window as any).__oldPageMarker)).toBeUndefined();
  expect(f.afterChange.length).toBeGreaterThan(0);
  expect(f.afterChange.every((p) => p === "Bob")).toBe(true);
  // The other connection's page was not reloaded by the hosted page's change.
  await expect(other.getByTestId("setup")).toContainText("ZebraAlice");
});

test("a hosted page stays when the same sign-in answers, or the check fails", async ({ context }) => {
  const f = freshFlags();
  const page = await context.newPage();
  await installHosted(page, f);
  await page.goto(`/#/new`);
  const input = page.getByPlaceholder(/GitHub repositories|clone URL/).first();
  await input.click();
  await expect(input).toBeVisible();
  await input.fill("HalfTypedZebra");
  await expect(input).toHaveValue("HalfTypedZebra");
  await page.evaluate(() => { (window as any).__staysMarker = "SameSigninZebra"; });
  // Both load checks answered, so the counts below start from a settled load.
  await expect.poll(() => f.sessionAnswered).toBeGreaterThanOrEqual(2);
  const setups = f.setupCalls;
  const sessions = f.sessionCalls;
  const answered = f.sessionAnswered;
  await page.bringToFront();
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  // Wait for the check's answer, then a second past it: a wrong reload would
  // have replaced the marker, the text and the setup count by then.
  await expect.poll(() => f.sessionAnswered).toBeGreaterThan(answered);
  await page.waitForTimeout(1000);
  expect(await page.evaluate(() => (window as any).__staysMarker)).toBe("SameSigninZebra");
  expect(f.setupCalls).toBe(setups);
  await expect(input).toHaveValue("HalfTypedZebra");
  f.sessionFail = true;
  const sessions2 = f.sessionCalls;
  const answered2 = f.sessionAnswered;
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  await expect.poll(() => f.sessionAnswered).toBeGreaterThan(answered2);
  await page.waitForTimeout(1000);
  expect(await page.evaluate(() => (window as any).__staysMarker)).toBe("SameSigninZebra");
  expect(f.setupCalls).toBe(setups);
  await expect(input).toHaveValue("HalfTypedZebra");
});

test("a 401 once the sign-in is known reloads exactly once, and the page loads on", async ({ context }) => {
  const f = freshFlags();
  const page = await context.newPage();
  await installHosted(page, f);
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  await page.evaluate(() => { (window as any).__marker = "Before401Zebra"; });
  await expect.poll(() => f.sessionAnswered).toBeGreaterThanOrEqual(2);
  f.sessionStatus = 401;
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  // The reload clears the marker; the check is async, so poll past the navigation.
  await expect.poll(async () => {
    try { return await page.evaluate(() => (window as any).__marker); } catch { return "navigating"; }
  }).toBeUndefined();
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  // A second focus does not reload again.
  await page.evaluate(() => { (window as any).__marker = "After401Zebra"; });
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  await page.waitForTimeout(1000);
  expect(await page.evaluate(() => (window as any).__marker)).toBe("After401Zebra");
});

test("the first sign-in id after loading without one starts afresh in place, once, and a half-typed draft survives", async ({ context }) => {
  const f = freshFlags();
  f.sessionStatus = 503;
  const page = await context.newPage();
  await installHosted(page, f);
  await page.goto(`/#/p/quark`);
  const box = page.getByTestId("coordinator-chat").getByRole("textbox").first();
  await expect(box).toBeVisible();
  await box.fill("HalfTypedDraftZebra");
  await expect(box).toHaveValue("HalfTypedDraftZebra");
  // Load the setup page as Alice while the check still answers 503.
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  await page.evaluate(() => { (window as any).__marker = "BeforeFirstIdZebra"; });
  const epochBefore = await epoch(page);
  // The check now answers with an id for the first time: Bob's.
  f.sessionStatus = 200;
  f.person = "Bob";
  const answeredBefore = f.sessionAnswered;
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  // Exactly one more new-sign-in start, in place: the window's marker
  // survives, the setup now shows Bob and no longer Alice.
  await expect.poll(() => epoch(page)).toBe(epochBefore + 1);
  await expect(page.getByTestId("setup")).toContainText("ZebraBob");
  await expect(page.getByTestId("setup")).not.toContainText("ZebraAlice");
  // The focus check and the fresh start's own check have both answered.
  await expect.poll(() => f.sessionAnswered).toBeGreaterThan(answeredBefore + 1);
  await page.waitForTimeout(1000);
  expect(await page.evaluate(() => (window as any).__marker)).toBe("BeforeFirstIdZebra");
  // And only once: a second focus starts nothing more.
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  await page.waitForTimeout(1000);
  expect(await epoch(page)).toBe(epochBefore + 1);
  expect(await page.evaluate(() => (window as any).__marker)).toBe("BeforeFirstIdZebra");
  // The half-typed draft is kept.
  await page.goto(`/#/p/quark`);
  await expect(page.getByTestId("coordinator-chat").getByRole("textbox").first()).toBeVisible();
  await expect(page.getByTestId("coordinator-chat").getByRole("textbox").first()).toHaveValue("HalfTypedDraftZebra");
});

test("a 401 after loading without an id starts afresh in place, once", async ({ context }) => {
  const f = freshFlags();
  f.sessionStatus = 503;
  const page = await context.newPage();
  await installHosted(page, f);
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  await page.evaluate(() => { (window as any).__marker = "Before401AfterFailZebra"; });
  const epochBefore = await epoch(page);
  const sessions = f.sessionCalls;
  const answeredBefore = f.sessionAnswered;
  f.sessionStatus = 401;
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  // Exactly one more new-sign-in start, in place: the marker survives
  // and the setup loads again.
  await expect.poll(() => epoch(page)).toBe(epochBefore + 1);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  expect(f.sessionCalls).toBeGreaterThan(sessions);
  // The focus check and the fresh start's own check have both answered,
  // so the second focus below starts from a settled load.
  await expect.poll(() => f.sessionAnswered).toBeGreaterThan(answeredBefore + 1);
  await page.waitForTimeout(1000);
  expect(await page.evaluate(() => (window as any).__marker)).toBe("Before401AfterFailZebra");
  // And only once: a second focus asks nothing and starts nothing more.
  const settledSessions = f.sessionCalls;
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  await page.waitForTimeout(1000);
  expect(await epoch(page)).toBe(epochBefore + 1);
  expect(f.sessionCalls).toBe(settledSessions);
  expect(await page.evaluate(() => (window as any).__marker)).toBe("Before401AfterFailZebra");
});

test("a Quark with no session endpoint stops asking and never reloads", async ({ context }) => {
  const f = freshFlags();
  f.sessionStatus = 404;
  const page = await context.newPage();
  await installHosted(page, f);
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  await page.evaluate(() => { (window as any).__marker = "NoEndpointZebra"; });
  await expect.poll(() => f.sessionAnswered).toBeGreaterThanOrEqual(1);
  const sessions = f.sessionCalls;
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  await page.waitForTimeout(1000);
  expect(f.sessionCalls).toBe(sessions);
  expect(await page.evaluate(() => (window as any).__marker)).toBe("NoEndpointZebra");
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
});

test("a setup answer delayed until after the change does not fill the reloaded page", async ({ context }) => {
  const f = freshFlags();
  const page = await context.newPage();
  await installHosted(page, f);
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  f.holdSetup = true;
  await page.getByRole("button", { name: "Check again" }).click();
  await expect.poll(() => f.setupCalls).toBeGreaterThan(1);
  await expect.poll(() => f.sessionAnswered).toBeGreaterThanOrEqual(2);
  const other = await context.newPage();
  await other.goto("about:blank");
  await other.bringToFront();
  f.person = "Bob";
  f.changed = true;
  await page.bringToFront();
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  await expect(page.getByTestId("setup")).toContainText("ZebraBob");
  await page.evaluate(() => (window as any).__releaseHeldSetup());
  await page.waitForTimeout(200);
  await expect(page.getByTestId("setup")).toContainText("ZebraBob");
  await expect(page.getByTestId("setup")).not.toContainText("ZebraAlice");
  expect(f.afterChange.length).toBeGreaterThan(0);
  expect(f.afterChange.every((p) => p === "Bob")).toBe(true);
});

test("a focus during the second load check still reloads once the sign-in ends", async ({ context }) => {
  const f = freshFlags();
  f.delaySecondSession = true;
  const page = await context.newPage();
  await installHosted(page, f);
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  await page.evaluate(() => { (window as any).__marker = "Before401Zebra"; });
  // The second load check has arrived, but its answer is still held back.
  // Changing the stand-in now and focusing must not be answered with the
  // old answer: one more check after it runs sees the 401 and reloads.
  await expect.poll(() => f.sessionCalls).toBeGreaterThanOrEqual(2);
  f.sessionStatus = 401;
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  await expect.poll(async () => {
    try { return await page.evaluate(() => (window as any).__marker); } catch { return "navigating"; }
  }).toBeUndefined();
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  // The follow-up check has answered (the 401 that reloaded the page) and
  // the reloaded page's own load check has answered too, so a second focus
  // has nothing left to reload from.
  await expect.poll(() => f.sessionAnswered).toBeGreaterThanOrEqual(4);
  await page.evaluate(() => { (window as any).__marker = "After401Zebra"; });
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
  await page.waitForTimeout(1000);
  expect(await page.evaluate(() => (window as any).__marker)).toBe("After401Zebra");
});
