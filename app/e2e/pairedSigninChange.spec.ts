// A page served by a Quark itself has no /v1/auth/web/session route: after
// its 404 the page asks GET /v1/paired-devices and follows the entry marked
// current. Another tab signing in as another device reloads it on focus; the
// same device, a failed check, or a Quark that signs nobody in with a code
// leaves it alone.
import { expect, test, type Page } from "@playwright/test";

const ORIGIN = "http://127.0.0.1:1421";

interface Flags { device: "Alice" | "Bob"; signedIn: boolean; pairedStatus: number; pairedCalls: number; pairedAnswered: number; sessionCalls: number }
const freshFlags = (): Flags => ({ device: "Alice", signedIn: true, pairedStatus: 200, pairedCalls: 0, pairedAnswered: 0, sessionCalls: 0 });

const epoch = (page: Page) => page.evaluate(() => (window as any).__quark.getState().signinEpoch as number);

async function focus(page: Page) {
  await page.bringToFront();
  await page.evaluate(() => { window.dispatchEvent(new Event("focus")); document.dispatchEvent(new Event("visibilitychange")); });
}

async function installPaired(page: Page, f: Flags) {
  await page.route(`${ORIGIN}/v1/**`, async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/v1/health") {
      if (!f.signedIn) return route.fulfill({ status: 401, json: { error: { code: "pairing_required" } } });
      return route.fulfill({ json: { status: "ok", version: "0.5.0", engine: "mock", last_seq: 0, capabilities: {} } });
    }
    if (url.pathname === "/v1/setup") {
      return route.fulfill({ json: { ready: true, checks: [{ id: "git", title: "git", required: true, why: "Repos", status: "ok", detail: `Zebra${f.device}` }] } });
    }
    if (url.pathname === "/v1/projects") return route.fulfill({ json: [{ id: "quark", name: "Quark", created_at: "2026-12-01T00:00:00Z", updated_at: "2026-12-01T00:00:00Z" }] });
    if (url.pathname === "/v1/projects/quark") return route.fulfill({ json: { id: "quark", name: "Quark", created_at: "2026-12-01T00:00:00Z", updated_at: "2026-12-01T00:00:00Z" } });
    if (url.pathname.endsWith("/persona")) return route.fulfill({ json: { project_id: "quark", persona: { id: "test", name: "Test", builtin: false, address: null, voice: "", vocabulary: [], roles: { coordinator: "coordinator" }, ui_labels: {} }, project_override: null, default: "plain", fallback: null } });
    if (url.pathname.endsWith("/context")) return route.fulfill({ json: { coordinator_id: "quark", compaction: { auto: false }, compacting: "idle" } });
    if (url.pathname === "/v1/personas") return route.fulfill({ json: { packs: [], default: "plain" } });
    if (url.pathname === "/v1/preferences" || url.pathname === "/v1/collections") return route.fulfill({ status: 404 });
    return route.fulfill({ headers: { "content-type": "application/json" }, body: route.request().method() === "GET" ? "[]" : "{}" });
  });
  await page.route(`${ORIGIN}/v1/auth/web/session`, async (route) => {
    f.sessionCalls++;
    return route.fulfill({ status: 404, json: { error: { code: "route_not_found" } } });
  });
  const entry = (device: string, current: boolean) => ({ id: `dev-${device.toLowerCase()}`, name: device, kind: "browser", paired_at: "2026-12-01T00:00:00Z", last_seen_at: "2026-12-01T00:00:00Z", current });
  await page.route(`${ORIGIN}/v1/paired-devices`, async (route) => {
    f.pairedCalls++;
    const answer = async () => {
      try {
        if (f.pairedStatus !== 200) await route.fulfill({ status: f.pairedStatus, json: { error: { code: f.pairedStatus === 409 ? "pairing_off" : "unavailable" } } });
        else if (!f.signedIn) await route.fulfill({ status: 401, json: { error: { code: "pairing_required" } } });
        else await route.fulfill({ json: [entry(f.device, true), entry(f.device === "Alice" ? "Bob" : "Alice", false)] });
      } catch { return; }
      // Counted only once the answer has been sent, not when it was fixed.
      f.pairedAnswered++;
    };
    await answer();
  });
  await page.route(`${ORIGIN}/v1/paired-devices/pair`, async (route) => {
    f.signedIn = true;
    f.device = "Bob";
    return route.fulfill({ status: 201, json: { device: entry("Bob", true) } });
  });
  await page.routeWebSocket(/\/v1\/events/, () => { /* hold the stream open */ });
  await page.route(`${ORIGIN}/`, async (route) => {
    const res = await route.fetch();
    return route.fulfill({ response: res, body: (await res.text()).replace("<head>", '<head><meta name="quark-hosted" content="1">') });
  });
}

test("the first tab reloads when another tab signs in as another device, and nothing of the former load stays", async ({ context }) => {
  const f = freshFlags();
  const page = await context.newPage();
  await installPaired(page, f);
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  const other = await context.newPage();
  const fOther = freshFlags();
  fOther.device = "Bob";
  await installPaired(other, fOther);
  await other.goto(`/#/setup`);
  await expect(other.getByTestId("setup")).toContainText("ZebraBob");
  // Both load checks (at load and at connect) answered before the device
  // changes, so a reload from now on can only come from the focus below.
  await expect.poll(() => f.pairedAnswered).toBeGreaterThanOrEqual(2);
  await page.evaluate(() => { (window as any).__oldPageMarker = "AliceEraZebra"; });
  // The other tab signed in as Bob: the first tab's cookie now belongs to Bob.
  f.device = "Bob";
  const answeredBefore = f.pairedAnswered;
  await focus(page);
  await expect.poll(() => f.pairedAnswered).toBeGreaterThan(answeredBefore);
  await expect(page.getByTestId("setup")).toContainText("ZebraBob");
  await expect.poll(() => page.evaluate(() => (window as any).__oldPageMarker)).toBeUndefined();
});

test("the same device and a failed check keep the page and half-typed text", async ({ context }) => {
  const f = freshFlags();
  const page = await context.newPage();
  await installPaired(page, f);
  await page.goto(`/#/new`);
  const input = page.getByPlaceholder(/GitHub repositories|clone URL/).first();
  await expect(input).toBeVisible();
  await input.fill("HalfTypedZebra");
  await page.evaluate(() => { (window as any).__staysMarker = "SameDeviceZebra"; });
  // Both load checks answered, so the next answer is the focus's own.
  await expect.poll(() => f.pairedAnswered).toBeGreaterThanOrEqual(2);
  const answered = f.pairedAnswered;
  await focus(page);
  await expect.poll(() => f.pairedAnswered).toBeGreaterThan(answered);
  await page.waitForTimeout(1000);
  expect(await page.evaluate(() => (window as any).__staysMarker)).toBe("SameDeviceZebra");
  await expect(input).toHaveValue("HalfTypedZebra");
  f.pairedStatus = 503;
  const answered2 = f.pairedAnswered;
  await focus(page);
  await expect.poll(() => f.pairedAnswered).toBeGreaterThan(answered2);
  await page.waitForTimeout(1000);
  expect(await page.evaluate(() => (window as any).__staysMarker)).toBe("SameDeviceZebra");
  await expect(input).toHaveValue("HalfTypedZebra");
});

test("a 401 once the device is known reloads once and shows the code screen, and a second focus reloads no more", async ({ context }) => {
  const f = freshFlags();
  const page = await context.newPage();
  await installPaired(page, f);
  let loads = 0;
  page.on("framenavigated", (frame) => { if (frame === page.mainFrame()) loads++; });
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  // The page knows its device: both load checks answered.
  await expect.poll(() => f.pairedAnswered).toBeGreaterThanOrEqual(2);
  await page.evaluate(() => { (window as any).__marker = "KnownDeviceZebra"; });
  const loadsBefore = loads;
  // The sign-in ends everywhere: health and the paired list answer 401.
  f.signedIn = false;
  await focus(page);
  // Exactly one reload: the marker is gone and the code screen is showing.
  await expect.poll(async () => {
    try { return await page.evaluate(() => (window as any).__marker); } catch { return "navigating"; }
  }).toBeUndefined();
  await expect(page.getByTestId("enter-code")).toBeVisible();
  expect(loads).toBe(loadsBefore + 1);
  // A second focus asks nothing and reloads no more.
  await page.evaluate(() => { (window as any).__marker = "CodeScreenZebra"; });
  await focus(page);
  await page.waitForTimeout(3000);
  expect(loads).toBe(loadsBefore + 1);
  expect(await page.evaluate(() => (window as any).__marker)).toBe("CodeScreenZebra");
  await expect(page.getByTestId("enter-code")).toBeVisible();
});

test("a 409 never reloads and asks no more", async ({ context }) => {
  const f = freshFlags();
  f.pairedStatus = 409;
  const page = await context.newPage();
  await installPaired(page, f);
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  await page.evaluate(() => { (window as any).__marker = "NoPairingZebra"; });
  await expect.poll(() => f.pairedAnswered).toBeGreaterThanOrEqual(1); // the 409 answer has been sent
  await page.waitForTimeout(1000); // let the load and connect checks settle
  const paired = f.pairedCalls;
  await focus(page);
  await page.waitForTimeout(1000);
  expect(f.pairedCalls).toBe(paired);
  expect(await page.evaluate(() => (window as any).__marker)).toBe("NoPairingZebra");
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
});

test("signing in with a code in this window starts exactly once", async ({ context }) => {
  const f = freshFlags();
  f.signedIn = false;
  const page = await context.newPage();
  await installPaired(page, f);
  await page.goto(`/#/setup`);
  await expect(page.getByTestId("enter-code")).toBeVisible();
  await page.evaluate(() => { (window as any).__marker = "CodeScreenZebra"; });
  const before = await epoch(page);
  await page.getByTestId("pair-code").fill("BCDF-GHJK");
  await page.getByTestId("pair-submit").click();
  await expect(page.getByTestId("setup")).toContainText("ZebraBob");
  expect(await epoch(page)).toBe(before + 1);
  expect(await page.evaluate(() => (window as any).__marker)).toBe("CodeScreenZebra");
});
