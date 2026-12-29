// Pages start afresh when a new sign-in begins on the same connection: screens and
// module caches start empty for each sign-in. A same-sign-in start (a wake, a retry)
// leaves the page in place.
import { expect, test, type Page } from "@playwright/test";

const DAEMON = "http://127.0.0.1:7392";
const CORS = { "access-control-allow-origin": "*", "access-control-allow-methods": "*", "access-control-allow-headers": "*" };
const open = (page: Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);
/** The exact word, not a substring: "disconnected" contains "connected". */
const waitConnected = (page: Page) => expect(page.getByTestId("connection")).toHaveText("connected");

interface Flags { expired: boolean; asleep: boolean; down: boolean; dropQuark: boolean; person: "Alice" | "Bob"; healthInstance: string | null }
const freshFlags = (): Flags => ({ expired: false, asleep: false, down: false, dropQuark: false, person: "Alice", healthInstance: null });

async function install(page: Page, f: Flags) {
  const refused = (route: any) =>
    f.asleep
      ? route.fulfill({ status: 503, contentType: "application/json", headers: { ...CORS, "access-control-expose-headers": "x-quark-workspace-asleep", "x-quark-workspace-asleep": "1" }, body: JSON.stringify({ error: { code: "workspace_asleep", message: "asleep" } }) })
      : route.fulfill({ status: 401, headers: { ...CORS, "content-type": "application/json" }, body: JSON.stringify({ error: { code: "not_signed_in", message: "sign in again" } }) });
  await page.route(`${DAEMON}/v1/**`, async (route) => {
    if (f.expired || f.asleep) return refused(route);
    return route.continue();
  });
  await page.route(`${DAEMON}/v1/health`, async (route) => {
    if (f.down) return route.abort();
    if (f.expired || f.asleep) return refused(route);
    // Take the mock's own answer, and change only what a test needs: the
    // instance and capabilities. Its true `last_seq` is the cursor the page
    // starts from; answering 0 would replay every event since the daemon
    // began, resurrecting Projects the snapshot had just dropped.
    try {
      const real = await (await route.fetch()).json();
      return route.fulfill({ headers: { "content-type": "application/json" }, body: JSON.stringify({
        ...real,
        ...(f.healthInstance ? { instance_id: f.healthInstance } : {}),
        capabilities: { pairing: true },
      }) });
    } catch { return route.abort(); }
  });
  await page.route(`${DAEMON}/v1/projects*`, async (route) => {
    if (new URL(route.request().url()).pathname !== "/v1/projects" || !f.dropQuark) return route.continue();
    // The page may drop the request (a navigation, the test ending) before the
    // answer is read; then there is no body to filter, so abort it instead of
    // leaving the request open.
    try {
      const res = await route.fetch();
      const list = JSON.parse(await res.text());
      return route.fulfill({ headers: { "content-type": "application/json" }, body: JSON.stringify(list.filter((p: any) => p.id !== "quark")) });
    } catch { return route.abort(); }
  });
  await page.route(`${DAEMON}/v1/projects/quark/metrics*`, async (route) => {
    if (f.expired || f.asleep) return refused(route);
    try {
      const res = await route.fetch();
      const json = JSON.parse(await res.text());
      json.accounts = [{ account_id: "a1", harness: "claude-code", label: `Zebra${f.person}`, tasks: 1, quota: { state: "ok", remaining_percent: 50 } }];
      return route.fulfill({ headers: { "content-type": "application/json" }, body: JSON.stringify(json) });
    } catch { return route.abort(); }
  });
  await page.route(`${DAEMON}/v1/setup`, async (route) => {
    if (f.expired || f.asleep) return refused(route);
    // Fixed data: only the first check's detail names the sign-in, so no answer
    // needs reading back from the daemon.
    const checks = [
      { id: "git", title: "git", required: true, why: "Repos, worktrees, branches and merges.", status: "ok", detail: `Zebra${f.person}` },
      { id: "gh", title: "GitHub CLI", required: true, why: "Cloning, the PR center and merges.", status: "ok", detail: "gh version 2.83.0 at /opt/homebrew/bin/gh" },
    ];
    return route.fulfill({ headers: { "content-type": "application/json" }, body: JSON.stringify({ ready: true, checks }) });
  });
  await page.route(`${DAEMON}/v1/forge/repositories*`, async (route) => {
    if (f.expired || f.asleep) return refused(route);
    const name = f.person === "Alice" ? "AliceZebra/repo" : "BobZebra/repo";
    return route.fulfill({ headers: CORS, json: [{ full_name: name, private: false, archived: false, description: null, pushed_at: "2026-12-01T00:00:00Z", ssh_url: `git@github.com:${name}.git`, clone_url: `https://github.com/${name}` }] });
  });
}

/**
 * Changes `quark` through the daemon's own API, as a settings spec does: each
 * change emits `project.updated`. A health answer at the real sequence means
 * the page never replays them; a stale one resurrects the Project. The
 * original value is restored, so later specs see no change.
 */
async function changeQuark(page: Page) {
  const url = `${DAEMON}/v1/projects/quark/settings`;
  const initial = (await (await page.request.get(url)).json()).standing_approval as boolean;
  for (let i = 0; i < 3; i++) {
    const r = await page.request.patch(url, { data: { standing_approval: i % 2 === 0 ? !initial : initial } });
    if (!r.ok()) throw new Error(`changing quark failed: ${r.status()}`);
  }
  const r = await page.request.patch(url, { data: { standing_approval: initial } });
  if (!r.ok()) throw new Error(`restoring quark failed: ${r.status()}`);
}

/** Ends the sign-in from the Metrics Refresh, then signs the other person in on the same connection. */
async function signInAgain(page: Page, f: Flags) {
  f.expired = true;
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(page.getByTestId("auth-expired-banner")).toBeVisible();
  f.expired = false;
  f.person = "Bob";
  await page.getByTestId("sign-in-again").click();
}

/**
 * Cuts the event stream so the app asks the daemon again. The returned cut
 * fails loudly when no stream has been captured yet, and awaits the close,
 * so a call proves it reached a real stream instead of cutting nothing.
 * Callers wait for "connected" first: the settings can show before the
 * stream handler has run.
 */
async function cutEvents(page: Page): Promise<() => Promise<void>> {
  let stream: any = null;
  await page.routeWebSocket(/\/v1\/events/, (ws) => {
    ws.connectToServer();
    stream = ws;
  });
  return async () => {
    if (!stream) throw new Error("cutEvents: no event stream to cut yet — wait for the connection before cutting");
    await stream.close();
  };
}

test("Setup reloads for the next sign-in", async ({ page }) => {
  const f = freshFlags();
  await install(page, f);
  await open(page, "#/setup");
  await expect(page.getByTestId("setup")).toContainText("ZebraAlice");
  f.expired = true;
  await page.getByRole("button", { name: "Check again" }).click();
  await expect(page.getByTestId("auth-expired-banner")).toBeVisible();
  f.expired = false;
  f.person = "Bob";
  await page.getByTestId("sign-in-again").click();
  await expect(page.getByTestId("setup")).toContainText("ZebraBob");
  await expect(page.getByTestId("setup")).not.toContainText("ZebraAlice");
});

test("the shell drawer and an open Quick ask start afresh for the next sign-in", async ({ page }) => {
  const f = freshFlags();
  await install(page, f);
  const cut = await cutEvents(page);
  const streamEvents: string[] = [];
  page.on("websocket", (ws) => {
    if (!ws.url().includes("/v1/shells/")) return;
    streamEvents.push("open");
    ws.on("close", () => streamEvents.push("close"));
  });
  let shellDeletes = 0;
  page.on("request", (r) => { if (r.method() === "DELETE" && r.url().includes("/v1/shells/")) shellDeletes++; });
  await open(page, "#/p/quark");
  await waitConnected(page);
  await page.keyboard.press("Control+Backquote");
  const drawer = page.getByTestId("shell-drawer");
  const term = drawer.locator('[data-testid^="shell-term-"]').first();
  await expect(term).toContainText("$");
  await term.click();
  await page.keyboard.type("echo AliceMarkerZebra");
  await expect(term).toContainText("AliceMarkerZebra");
  await page.keyboard.press("Control+Shift+k");
  await expect(page.getByTestId("quick-ask")).toBeVisible();
  await expect.poll(() => streamEvents.filter((e) => e === "open").length).toBe(1);

  f.expired = true;
  await cut();
  await expect(page.getByTestId("auth-expired-banner")).toBeVisible();
  f.expired = false;
  f.person = "Bob";
  // The open Quick ask covers the banner, so click the button itself.
  await page.evaluate(() => document.querySelector('[data-testid="sign-in-again"]')?.click());
  await expect(page.getByTestId("quick-ask")).toHaveCount(0);
  await expect(page.getByTestId("shell-drawer")).toHaveCount(0);

  await page.keyboard.press("Control+Backquote");
  const fresh = page.getByTestId("shell-drawer").locator('[data-testid^="shell-term-"]').first();
  await expect(fresh).toContainText("$");
  // The old stream closed before a new one opened, and no shell was ended server-side.
  await expect.poll(() => streamEvents).toContain("close");
  expect(streamEvents.indexOf("close")).toBeLessThan(streamEvents.lastIndexOf("open"));
  expect(shellDeletes).toBe(0);
  // The reopened drawer takes keys.
  await fresh.click();
  await page.keyboard.type("echo BobMarkerZebra");
  await expect(fresh).toContainText("BobMarkerZebra");
});

test("switching connections does not end a shell on either connection", async ({ page }) => {
  const f = freshFlags();
  await install(page, f);
  const SECOND = "http://127.0.0.1:7393";
  await page.route(`${SECOND}/**`, async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/v1/health") {
      return route.fulfill({ headers: { "content-type": "application/json" }, body: JSON.stringify({ status: "ok", version: "0.5.0", engine: "mock", last_seq: 0, capabilities: {} }) });
    }
    if (url.pathname === "/v1/preferences" || url.pathname === "/v1/collections") return route.fulfill({ status: 404 });
    return route.fulfill({ headers: { "content-type": "application/json" }, body: route.request().method() === "GET" ? "[]" : "{}" });
  });
  let shellDeletes = 0;
  page.on("request", (r) => { if (r.method() === "DELETE" && r.url().includes("/v1/shells/")) shellDeletes++; });
  await open(page, "#/p/quark");
  await waitConnected(page);
  await page.keyboard.press("Control+Backquote");
  await expect(page.getByTestId("shell-drawer").locator('[data-testid^="shell-term-"]').first()).toContainText("$");

  await open(page, "#/connections/add");
  const dialog = page.getByTestId("add-connection");
  await dialog.getByTestId("add-connection-address").fill(SECOND);
  await dialog.getByRole("button", { name: "Check and add" }).click();
  await expect(dialog).toContainText("added");
  await dialog.getByRole("button", { name: "Switch now" }).click();
  await expect(page.getByTestId("shell-drawer")).toHaveCount(0);
  expect(shellDeletes).toBe(0);
});

test("a late persona answer for the last sign-in does not fill the cache", async ({ page }) => {
  const f = freshFlags();
  await install(page, f);
  let personaCalls = 0;
  let releaseFirst: () => void = () => {};
  const firstHeld = new Promise<void>((r) => { releaseFirst = r; });
  const pack = (role: string) => ({ project_id: "quark", persona: { id: "test", name: "Test", builtin: false, address: null, voice: "", vocabulary: [], roles: { coordinator: role }, ui_labels: {} }, project_override: null, default: "plain", fallback: null });
  await page.route(`${DAEMON}/v1/projects/quark/persona`, async (route) => {
    if (f.expired || f.asleep) return route.fulfill({ status: 401, headers: CORS, json: { error: { code: "not_signed_in", message: "sign in again" } } });
    personaCalls++;
    if (personaCalls === 1) { await firstHeld; return route.fulfill({ headers: CORS, json: pack("alice-mate") }); }
    return route.fulfill({ headers: CORS, json: pack("bob-mate") });
  });
  const cut = await cutEvents(page);
  await open(page, "#/p/quark");
  await expect.poll(() => personaCalls).toBe(1);
  await waitConnected(page);

  f.expired = true;
  await cut();
  await expect(page.getByTestId("auth-expired-banner")).toBeVisible();
  f.expired = false;
  f.person = "Bob";
  await page.getByTestId("sign-in-again").click();
  await expect.poll(() => personaCalls).toBeGreaterThanOrEqual(2);
  releaseFirst();
  await expect(page.getByLabel("Message the bob-mate")).toBeVisible();
  await expect(page.getByLabel("Message the alice-mate")).toHaveCount(0);
});

test("the forge repository list is not kept across a sign-in change", async ({ page }) => {
  const f = freshFlags();
  await install(page, f);
  await open(page, "#/new");
  const input = page.getByPlaceholder(/GitHub repositories|clone URL/).first();
  await input.click();
  await expect(page.getByText("AliceZebra/repo")).toBeVisible();
  await open(page, "#/p/quark/metrics");
  await expect(page.getByTestId("metrics-accounts")).toContainText("ZebraAlice");
  await signInAgain(page, f);
  await expect(page.getByTestId("metrics-accounts")).toContainText("ZebraBob");
  await open(page, "#/new");
  await page.getByPlaceholder(/GitHub repositories|clone URL/).first().click();
  await expect(page.getByText("BobZebra/repo")).toBeVisible();
  await expect(page.getByText("AliceZebra/repo")).toHaveCount(0);
});

test("typed draft text survives a sign-in change", async ({ page }) => {
  const f = freshFlags();
  await install(page, f);
  await open(page, "#/p/quark");
  const box = page.getByTestId("coordinator-chat").getByRole("textbox").first();
  await expect(box).toBeVisible();
  await box.fill("Keep this draft Zebra");
  await open(page, "#/p/quark/metrics");
  await expect(page.getByTestId("metrics-accounts")).toContainText("ZebraAlice");
  await signInAgain(page, f);
  await expect(page.getByTestId("metrics-accounts")).toContainText("ZebraBob");
  await open(page, "#/p/quark");
  await expect(page.getByTestId("coordinator-chat").getByRole("textbox").first()).toHaveValue("Keep this draft Zebra");
});

test("waking after sleep does not remount the page", async ({ page }) => {
  const f = freshFlags();
  await install(page, f);
  await open(page, "#/p/quark/settings");
  const name = page.getByTestId("settings-name");
  await expect(name).toBeVisible();
  await name.fill("TypedNameZebra");
  f.asleep = true;
  await page.getByTestId("settings-name-save").click();
  await expect(page.getByTestId("workspace-asleep-banner")).toBeVisible();
  await expect(name).toHaveValue("TypedNameZebra");
  f.asleep = false;
  f.healthInstance = "inst-wake-2";
  await page.getByTestId("resume-workspace").click();
  await expect(page.getByTestId("workspace-asleep-banner")).toHaveCount(0);
  await expect(name).toHaveValue("TypedNameZebra");
});

test("an automatic retry after the connection drops keeps typed text", async ({ page }) => {
  const f = freshFlags();
  f.healthInstance = "inst-1";
  await install(page, f);
  const cut = await cutEvents(page);
  let healthCalls = 0;
  let streams = 0;
  page.on("request", (r) => { if (r.url().includes("/v1/health")) healthCalls++; });
  page.on("websocket", (ws) => { if (ws.url().includes("/v1/events")) streams++; });
  await open(page, "#/p/quark/settings");
  const name = page.getByTestId("settings-name");
  await expect(name).toBeVisible();
  await waitConnected(page);
  await name.fill("TypedNameZebra");
  const healthBefore = healthCalls;
  const streamsBefore = streams;
  f.healthInstance = "inst-2";
  await cut();
  // Wait for proof the retry happened: a fresh health answer and a fresh
  // event stream, with the connection shown again.
  await expect.poll(() => healthCalls).toBeGreaterThan(healthBefore);
  await expect.poll(() => streams).toBeGreaterThan(streamsBefore);
  await waitConnected(page);
  await expect(name).toHaveValue("TypedNameZebra");
  await expect(page.getByTestId("auth-expired-banner")).toHaveCount(0);
});

test("the settings page says the Project does not exist once the store loads again without it", async ({ page }) => {
  const f = freshFlags();
  f.healthInstance = "inst-1";
  await changeQuark(page);
  await install(page, f);
  const cut = await cutEvents(page);
  await open(page, "#/p/quark/settings");
  await expect(page.getByTestId("settings-name")).toBeVisible();
  await waitConnected(page);
  f.healthInstance = "inst-2";
  f.dropQuark = true;
  await cut();
  await expect(page.getByText("This project does not exist on the daemon.")).toBeVisible();
});

test("Try again after a lost connection loads the page", async ({ page }) => {
  const f = freshFlags();
  f.down = true;
  await install(page, f);
  await open(page, "#/p/quark/settings");
  await expect(page.getByTestId("connection-down")).toBeVisible();
  f.down = false;
  await page.getByTestId("connection-retry").click({ force: true });
  await expect(page.getByTestId("settings-name")).toBeVisible();
});
