// Audit log (quark-uf9): list, order, filters, details, access states,
// retention, and the privacy rule that sign-in ids and emails never leave
// the page. Mock data uses invented people only.
import { expect, test, type Page, type Response } from "@playwright/test";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash = "#/audit-log") => page.goto(`/?daemon=${DAEMON}` + hash);
const setMode = async (_page: Page, body: object) => {
  const r = await fetch(`${DAEMON}/mock/audit-mode`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  expect(r.ok).toBe(true);
};
const reset = async (_page: Page) => {
  const r = await fetch(`${DAEMON}/mock/audit-reset`, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" });
  expect(r.ok).toBe(true);
};
// About is always in the app menu: its presence proves the menu is drawn
// (so an item's absence is real), its absence proves the menu is closed.
const openAppMenu = async (page: Page) => {
  await page.getByTestId("app-menu").click();
  await expect(page.getByTestId("nav-about")).toBeVisible();
};
const closeAppMenu = async (page: Page) => {
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("nav-about")).toHaveCount(0);
};
// waitForResponse resolves when the answer comes in, not when React has
// worked it in and drawn it. Wait for the response to finish, then two
// animation frames and a zero timeout after them, before checking what a
// person would see.
const settle = async (page: Page, response: Response) => {
  await response.finished();
  await page.evaluate(async () => {
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    await new Promise((r) => setTimeout(r, 0));
  });
};

test.beforeEach(async ({ page }) => { await reset(page); });
test.afterEach(async ({ page }) => { await reset(page); });

test("list is newest first by default and oldest first on switch, with a pruned note", async ({ page }) => {
  await open(page);
  const list = page.getByTestId("audit-list");
  await expect(list).toBeVisible();
  await expect(list.getByTestId("audit-entry").first()).toHaveAttribute("data-seq", "49");
  await expect(list.getByTestId("audit-entry").last()).toHaveAttribute("data-seq", "41");
  await expect(page.getByTestId("audit-pruned-note")).toContainText("deleted by age");
  await expect(page.getByTestId("audit-intro")).toContainText("365 days");

  await page.getByTestId("audit-order").click();
  await page.getByRole("option", { name: "Oldest first" }).click();
  await expect(list.getByTestId("audit-entry").first()).toHaveAttribute("data-seq", "41");
  await expect(list.getByTestId("audit-entry").last()).toHaveAttribute("data-seq", "49");
  await expect(page.getByTestId("audit-entry").filter({ hasText: "Changed how long entries are kept" }).first())
    .toContainText("90 days to 365 days");
});

test("filters by action domain and result, and paging appends", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 });
  await setMode(page, { audit_limit_cap: 3 });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await expect(page.getByTestId("audit-load-more")).toBeVisible();
  await page.getByTestId("audit-load-more").click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(6);
  // A filter starts again from the first page.
  await page.getByTestId("audit-filter-action").click();
  await page.getByRole("option", { name: "Secret actions" }).click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await expect(page.getByTestId("audit-entry").first()).toContainText("Set a secret");
  await page.getByTestId("audit-filter-result").click();
  await page.getByRole("option", { name: "Failed" }).click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(1);
  await expect(page.getByTestId("audit-entry").first()).toContainText("Failed");
});

test("details show sign-in ids, an unconfirmed person, and Only this person chips", async ({ page }) => {
  await open(page);
  await page.getByTestId("audit-entry").filter({ hasText: "Deleted a secret" }).click();
  await expect(page.getByTestId("audit-details")).toBeVisible();
  await expect(page.getByTestId("audit-unconfirmed-help")).toContainText("Not confirmed by a sign-in");
  await expect(page.getByTestId("audit-details")).toContainText("user-ada");
  await page.getByTestId("audit-only-accountable").click();
  await expect(page.getByTestId("audit-chip-person")).toContainText("Ada Lovelace");
  await expect(page.getByTestId("audit-chip-person")).not.toContainText("user-ada");
  // Every entry left is Ada's subject (one shows by email only, no name);
  // Grace Hopper's entry is gone.
  await expect(page.getByTestId("audit-entry")).not.toHaveCount(0);
  await expect(page.getByTestId("audit-list")).not.toContainText("Grace Hopper");
});

test("a declared entry reads as this computer, and a device stays a device", async ({ page }) => {
  // Only this test needs the declared/device entries, so it answers the
  // search itself instead of the shared mock list carrying them.
  const entries = [
    { seq: 51, id: "audit-51", format_version: 1, unknown_format: false, ts: "2026-12-24T14:00:00Z", action: "secret.delete", result: "done", target_kind: "project_secret", target_id: "sec_dev1", project_id: "quark",
      actor: { kind: "device", issuer: null, subject: null, name: null, email: null, proof: null, proven: false, device_id: "dev_phone_1", id: null },
      accountable: { source: "declared", issuer: "urn:quark:instance:inst_1", subject: "rand_1", name: null, email: null, proof: "declared", proven: false }, before: null, after: null, count: null },
    { seq: 50, id: "audit-50", format_version: 1, unknown_format: false, ts: "2026-12-24T13:00:00Z", action: "secret.create", result: "done", target_kind: "project_secret", target_id: "sec_declared1", project_id: "quark",
      actor: { kind: "person", issuer: "urn:quark:instance:inst_1", subject: "rand_1", name: null, email: null, proof: "declared", proven: false },
      accountable: { source: "declared", issuer: "urn:quark:instance:inst_1", subject: "rand_1", name: null, email: null, proof: "declared", proven: false }, before: null, after: null, count: null },
  ];
  await page.route("**/v1/audit-log/search", async (route) => {
    await route.fulfill({ headers: { "access-control-allow-origin": "*" }, json: {
      entries, has_more: false, next_cursor: null, retention_days: 365,
      pruned: { max_deleted_seq: 40, latest_deleted_ts: "2026-11-20T09:00:00Z", total_deleted: 40, pruned_at: "2026-11-21T04:00:00Z" },
    } });
  });
  await open(page);
  // The list: a declared actor is this computer, not confirmed; a
  // device actor stays a device.
  const declared = page.getByTestId("audit-entry").filter({ hasText: "sec_declared1" }).first();
  await expect(declared).toContainText("This computer");
  await expect(declared).toContainText("not confirmed by a sign-in");
  const device = page.getByTestId("audit-entry").filter({ hasText: "sec_dev1" }).first();
  // Actor is the device; the accountable column is the declared
  // person, so "This computer" appears only for the accountable.
  await expect(device).toContainText("A device");
  await expect(device).toContainText("This computer");
  // Details for the declared entry: why, in plain words.
  await declared.click();
  await expect(page.getByTestId("audit-details")).toContainText("nobody signs in on this Quark");
  await page.keyboard.press("Escape");
  // Details for the device entry: the device id, and the same why
  // for its declared accountable person.
  await device.click();
  await expect(page.getByTestId("audit-details")).toContainText("dev_phone_1");
  await expect(page.getByTestId("audit-details")).toContainText("nobody signs in on this Quark");
  await expect(page.getByTestId("audit-details")).toContainText("not confirmed by a sign-in");
});

test("details for a newer-format entry say so, and refused shows its count", async ({ page }) => {
  await open(page);
  await page.getByTestId("audit-entry").filter({ hasText: "Set a secret" }).click();
  await expect(page.getByTestId("audit-details")).toContainText("from a newer Quark");
  await page.keyboard.press("Escape");
  await page.getByTestId("audit-entry").filter({ hasText: "Refused a sign-in" }).click();
  await expect(page.getByTestId("audit-details")).toContainText("7 attempts");
});

test("403, 501, 404 and failed load have plain pages", async ({ page }) => {
  await setMode(page, { mode: "forbidden" });
  await open(page);
  await expect(page.getByTestId("audit-no-access")).toContainText("Only admins of this Quark can see the audit log");
  await expect(page.getByTestId("app-menu")).toBeVisible();
  await openAppMenu(page);
  await expect(page.getByTestId("nav-audit-log")).toHaveCount(0);
  await closeAppMenu(page);

  await setMode(page, { mode: "disabled" });
  await page.reload();
  await expect(page.getByTestId("audit-disabled")).toContainText("not available here");

  await setMode(page, { mode: "missing" });
  await page.reload();
  await expect(page.getByTestId("audit-unavailable")).toContainText("does not offer an audit log");

  await setMode(page, { mode: "fail" });
  await page.reload();
  await expect(page.getByTestId("audit-failed")).toBeVisible();
  await expect(page.getByTestId("audit-failed")).toContainText("could not be loaded");
});

test("shortening retention asks first and saves; a failed save keeps the old value", async ({ page }) => {
  await open(page);
  await page.getByTestId("audit-retention-change").click();
  await expect(page.getByTestId("audit-retention-dialog")).toBeVisible();
  await page.getByTestId("audit-retention-days").fill("90");
  await page.getByTestId("audit-retention-dialog").getByRole("button", { name: "Save" }).click();
  await expect(page.getByTestId("audit-retention-confirm")).toBeVisible();
  await expect(page.getByTestId("audit-retention-confirm")).toContainText("deleted for good");
  await page.getByTestId("audit-retention-confirm").getByRole("button", { name: "Shorten and delete older entries" }).click();
  await expect(page.getByTestId("audit-intro")).toContainText("90 days");

  // A failed save: the dialog is open and the daemon starts failing before
  // the confirmation is acted on, so the old value (90) stays visible.
  await page.getByTestId("audit-retention-change").click();
  await page.getByTestId("audit-retention-days").fill("30");
  await page.getByTestId("audit-retention-dialog").getByRole("button", { name: "Save" }).click();
  await expect(page.getByTestId("audit-retention-confirm")).toBeVisible();
  await setMode(page, { mode: "fail" });
  await page.getByTestId("audit-retention-confirm").getByRole("button", { name: "Shorten and delete older entries" }).click();
  await expect(page.getByTestId("audit-retention-error")).toBeVisible();
  await expect(page.getByTestId("audit-intro")).toContainText("90 days");
  await expect(page.getByTestId("audit-retention-days")).toHaveValue("90");
});

test("privacy: a person filter leaks no sign-in id or email into address, storage, console or dock", async ({ page }) => {
  const consoleText: string[] = [];
  page.on("console", (m) => consoleText.push(m.text()));
  await open(page);
  await page.getByTestId("audit-entry").filter({ hasText: "Signed in" }).click();
  await expect(page.getByTestId("audit-only-person")).toBeVisible();
  await expect(page.getByTestId("audit-only-accountable")).toHaveCount(0);
  await page.getByTestId("audit-only-person").click();
  await expect(page.getByTestId("audit-chip-person")).toBeVisible();
  const leaked = ["user-ada", "ada@example.test", "https://id.example.test"];
  for (const secret of leaked) {
    expect(page.url()).not.toContain(secret);
    expect(await page.evaluate((s) => JSON.stringify([localStorage, sessionStorage].map((st) => Array.from({ length: st.length }, (_, i) => `${st.key(i)}=${st.getItem(st.key(i))}`).join("|")).join("|")), secret)).not.toContain(secret);
    expect(consoleText.join("\n")).not.toContain(secret);
    const dock = page.getByTestId("dock");
    if (await dock.count()) expect(await dock.textContent()).not.toContain(secret);
  }
});

test("a very long name and target stay inside the row", async ({ page }) => {
  await open(page);
  const row = page.getByTestId("audit-entry").filter({ hasText: "Set a credential" });
  await expect(row).toBeVisible();
  await expect(row).toContainText("only-email@example.test");
  const overflow = await row.evaluate((el) => el.scrollWidth - el.clientWidth);
  expect(overflow).toBeLessThanOrEqual(1);
});

test("From/To stay visible and filter by time", async ({ page }) => {
  await open(page);
  await page.getByTestId("audit-filter-from").fill("2026-12-27T00:00");
  await expect(page.getByTestId("audit-filter-from")).toHaveValue("2026-12-27T00:00");
  await expect(page.getByTestId("audit-entry")).toHaveCount(2); // seq 49 and 48
  await page.getByTestId("audit-filter-to").fill("2026-12-28T00:00");
  await expect(page.getByTestId("audit-filter-to")).toHaveValue("2026-12-28T00:00");
  await expect(page.getByTestId("audit-entry")).toHaveCount(1);
  await expect(page.getByTestId("audit-entry").first()).toHaveAttribute("data-seq", "48");
});

test("a failed Load more shows the reason and Try again, without looping", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 });
  await setMode(page, { audit_limit_cap: 3 });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await setMode(page, { mode: "fail" });
  await page.getByTestId("audit-load-more").click();
  await expect(page.getByTestId("audit-load-more-error")).toBeVisible();
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await setMode(page, { mode: "ok" });
  await page.getByTestId("audit-load-more-error").getByRole("button", { name: "Try again" }).click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(6);
});

test("the audit page, drawer and dialogs are marked out of analytics", async ({ page }) => {
  await open(page);
  await expect(page.getByTestId("audit-list")).toBeVisible();
  await expect(page.locator(".screen.scroll")).toHaveClass(/ph-no-capture/);
  await page.getByTestId("audit-entry").first().click();
  await expect(page.getByTestId("audit-details")).toHaveClass(/ph-no-capture/);
  await page.keyboard.press("Escape");
  await page.getByTestId("audit-retention-change").click();
  await expect(page.getByTestId("audit-retention-dialog")).toHaveClass(/ph-no-capture/);
});

test("filters travel in a POST body only, never in any address or history", async ({ page }) => {
  const searches: { url: string; body: any }[] = [];
  page.on("request", (r) => {
    if (r.url().includes("/v1/audit-log/search")) searches.push({ url: r.url(), body: r.postDataJSON?.() });
  });
  await open(page);
  await page.getByTestId("audit-entry").filter({ hasText: "Signed in" }).click();
  await page.getByTestId("audit-only-person").click();
  await expect(page.getByTestId("audit-chip-person")).toBeVisible();
  const filtered = searches.filter((x) => x.body?.issuer);
  expect(filtered.length).toBeGreaterThan(0);
  for (const x of searches) {
    expect(x.url).not.toContain("user-ada");
    expect(x.url).not.toContain("id.example.test");
  }
  expect(filtered[0].body).toMatchObject({ issuer: "https://id.example.test", subject: "user-ada" });
  const hist = await page.evaluate(() => ({ url: location.href, entries: history.length, state: JSON.stringify(history.state ?? null) }));
  expect(JSON.stringify(hist)).not.toContain("user-ada");
  expect(hist.url).not.toContain("user-ada");
});

test("switching connection drops the old filter and rows", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 }); // short: the scroll sentinel must not auto-load
  const { spawn } = await import("node:child_process");
  const child = spawn("node", ["mock/daemon.mjs", "--port", "7521", "--quiet"], { cwd: process.cwd(), stdio: "ignore" });
  try {
    for (let i = 0; i < 60; i++) {
      try { if ((await fetch("http://127.0.0.1:7521/v1/health")).ok) break; } catch { /* not up yet */ }
      await new Promise((r) => setTimeout(r, 250));
    }
    await fetch("http://127.0.0.1:7521/mock/audit-mode", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ audit_limit_cap: 3 }) });
    // The cap must be live before the page loads, or the first page is uncapped.
    const first = await fetch("http://127.0.0.1:7521/v1/audit-log/search", { method: "POST", headers: { "content-type": "application/json" }, body: "{}" }).then((r) => r.json());
    expect(first.entries).toHaveLength(3);
    await page.goto("/?daemon=http://127.0.0.1:7521#/about");
    await page.evaluate(() => { location.hash = "#/audit-log"; });
    await expect(page.getByTestId("audit-entry")).toHaveCount(3);
    await page.getByTestId("audit-entry").filter({ hasText: "Set a secret" }).click();
    await page.getByTestId("audit-only-person").click();
    await expect(page.getByTestId("audit-chip-person")).toBeVisible();
    const seen: any[] = [];
    page.on("request", (r) => { if (r.url().includes("7392/v1/audit-log/search")) seen.push(r.postDataJSON?.()); });
    await page.goto("/?daemon=http://127.0.0.1:7392#/audit-log");
    await expect(page.getByTestId("audit-entry").first()).toHaveAttribute("data-seq", "49");
    await expect(page.getByTestId("audit-entry")).toHaveCount(9);
    await expect(page.getByTestId("audit-chip-person")).toHaveCount(0);
    expect(seen.length).toBeGreaterThan(0);
    for (const b of seen) expect(b?.subject).toBeUndefined();
  } finally { child.kill("SIGTERM"); }
});

test("phone width: who and result stay visible and filters stay usable", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page);
  await expect(page.getByTestId("audit-list")).toBeVisible();
  await expect(page.getByTestId("audit-entry").first()).toContainText("Done");
  await expect(page.getByTestId("audit-entry").first()).toContainText("Ada Lovelace");
  const overflow = await page.evaluate(() => {
    const el = document.querySelector(".screen.scroll") as HTMLElement;
    const row = document.querySelector("[data-testid='audit-entry']") as HTMLElement;
    return [el.scrollWidth - el.clientWidth, row.scrollWidth - row.clientWidth];
  });
  expect(overflow[0]).toBeLessThanOrEqual(1);
  expect(overflow[1]).toBeLessThanOrEqual(1);
  await page.getByTestId("audit-filter-result").click();
  await page.getByRole("option", { name: "Failed" }).click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(1);
});

test("1024px: nothing is cut without a way to read it", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  await open(page);
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow).toBeLessThanOrEqual(1);
  await expect(page.getByTestId("audit-entry").first()).toContainText("confirmed by sign-in");
});

test("a filter change while Load more is running resets the button and drops the late page", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 });
  await setMode(page, { audit_limit_cap: 3, audit_delay_ms: 1200 });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  // Only the Load more request carries a cursor; a filter change must not satisfy this.
  const latePage = page.waitForResponse((r) => r.url().includes("/v1/audit-log/search") && r.request().method() === "POST" && r.request().postDataJSON()?.before !== undefined);
  await page.getByTestId("audit-load-more").click();
  await expect(page.getByTestId("audit-load-more")).toBeDisabled();
  // Fast answers from here: the replacement load lands before the late
  // page (sent with the 1200 ms delay) arrives.
  await setMode(page, { audit_delay_ms: 0 });
  // Change the filter while the second page is still in flight.
  await page.getByTestId("audit-order").click();
  await page.getByRole("option", { name: "Oldest first" }).click();
  await expect(page.getByTestId("audit-entry").first()).toHaveAttribute("data-seq", "41");
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  // The late newest-first page must not add rows, and Load more must work:
  // wait until that answer has been worked in, then check what is drawn.
  await settle(page, await latePage);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await expect(page.getByTestId("audit-load-more")).toBeEnabled();
  await page.getByTestId("audit-load-more").click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(6);
  await expect(page.getByTestId("audit-entry").last()).toHaveAttribute("data-seq", "46");
});

test("switching connection in the app drops rows, drawer and filter without a reload", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 }); // short: the scroll sentinel must not auto-load
  const { spawn } = await import("node:child_process");
  const child = spawn("node", ["mock/daemon.mjs", "--port", "7521", "--quiet"], { cwd: process.cwd(), stdio: "ignore" });
  try {
    for (let i = 0; i < 60; i++) {
      try { if ((await fetch("http://127.0.0.1:7521/v1/health")).ok) break; } catch { /* not up yet */ }
      await new Promise((r) => setTimeout(r, 250));
    }
    await page.addInitScript(() => {
      const w = window as unknown as Record<string, number>;
      w.__loads = (w.__loads ?? 0) + 1;
    });
    // First connection: uncapped, last left on the audit page. Move the
    // hash so the app records this connection's last route.
    await page.goto("/?daemon=http://127.0.0.1:7392#/about");
    await page.evaluate(() => { location.hash = "#/audit-log"; });
    await expect(page.getByTestId("audit-entry")).toHaveCount(9);
    // Second connection: capped, last left on the audit page too.
    const capSet = await fetch("http://127.0.0.1:7521/mock/audit-mode", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ audit_limit_cap: 3 }) });
    expect(capSet.ok).toBe(true);
    const first = await fetch("http://127.0.0.1:7521/v1/audit-log/search", { method: "POST", headers: { "content-type": "application/json" }, body: "{}" }).then((r) => r.json());
    expect(first.entries).toHaveLength(3);
    await page.goto("/?daemon=http://127.0.0.1:7521#/about");
    await page.evaluate(() => { location.hash = "#/audit-log"; });
    await expect(page.getByTestId("audit-entry")).toHaveCount(3);
    await page.getByTestId("audit-entry").filter({ hasText: "Set a secret" }).click();
    await expect(page.getByTestId("audit-details")).toBeVisible();
    await page.getByTestId("audit-only-person").click();
    await expect(page.getByTestId("audit-chip-person")).toBeVisible();
    // A random mark set just before the switch: a reload would lose it.
    const mark = await page.evaluate(() => {
      const m = Math.random().toString(36).slice(2);
      (window as unknown as Record<string, string>).__mark = m;
      return m;
    });
    // Switch back through the app's own connection switcher, no reload.
    await page.getByTestId("connection-switcher").click();
    await page.getByTestId("ui-menu").getByTestId("connection-daemon:http://127.0.0.1:7392").click();
    await expect(page.getByTestId("audit-entry")).toHaveCount(9);
    await expect(page.getByTestId("audit-entry").first()).toHaveAttribute("data-seq", "49");
    await expect(page.getByTestId("audit-chip-person")).toHaveCount(0);
    await expect(page.getByTestId("audit-details")).toHaveCount(0);
    expect(await page.evaluate(() => (window as unknown as Record<string, string>).__mark)).toBe(mark);
  } finally { child.kill("SIGTERM"); }
});

test("no audit settings request until the menu opens, then one per opening", async ({ page }) => {
  const hits: string[] = [];
  page.on("request", (r) => { if (r.url().includes("/v1/audit-log/")) hits.push(r.url()); });
  await page.goto("/?daemon=http://127.0.0.1:7392#/");
  await expect(page.getByTestId("connection-switcher")).toBeVisible();
  await page.waitForLoadState("networkidle");
  await page.waitForTimeout(500);
  expect(hits).toEqual([]);
  await openAppMenu(page);
  await expect.poll(() => hits.length).toBe(1);
  expect(hits[0]).toContain("/v1/audit-log/settings");
  await closeAppMenu(page);
  await openAppMenu(page);
  await expect.poll(() => hits.length).toBe(2);
  expect(hits[1]).toContain("/v1/audit-log/settings");
});

test("a 401 while entries are on screen drops them", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 });
  await setMode(page, { audit_limit_cap: 3 });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await setMode(page, { mode: "unauthorized" });
  await page.getByTestId("audit-load-more").click();
  await expect(page.getByTestId("auth-expired-banner")).toBeVisible();
  await expect(page.getByTestId("audit-entry")).toHaveCount(0);
  await expect(page.getByTestId("audit-load-more")).toHaveCount(0);
});

test("sign-out then signing in again on the same connection leaves nothing of the first sign-in", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 }); // short: the scroll sentinel must not auto-load
  await open(page);
  await page.getByTestId("audit-entry").filter({ hasText: "Set a secret" }).click();
  await expect(page.getByTestId("audit-details")).toBeVisible();
  await page.getByTestId("audit-only-person").click();
  await expect(page.getByTestId("audit-chip-person")).toBeVisible();
  const mark = await page.evaluate(() => {
    const m = Math.random().toString(36).slice(2);
    (window as unknown as Record<string, string>).__mark = m;
    return m;
  });
  await setMode(page, { mode: "unauthorized" });
  // A fresh load answers 401: the sign-in has ended, with the page open.
  await page.getByTestId("audit-order").click();
  await page.getByRole("option", { name: "Oldest first" }).click();
  await expect(page.getByTestId("auth-expired-banner")).toBeVisible();
  await expect(page.getByTestId("audit-entry")).toHaveCount(0);
  await expect(page.getByTestId("audit-chip-person")).toHaveCount(0);
  await expect(page.getByTestId("audit-details")).toHaveCount(0);
  // Sign in again on the same connection, without a reload. A cap of 3
  // makes the second sign-in see different rows, so rows kept from the
  // first sign-in would be noticed.
  await setMode(page, { mode: "ok", audit_limit_cap: 3 });
  await page.getByTestId("sign-in-again").click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await expect(page.getByTestId("audit-chip-person")).toHaveCount(0);
  await expect(page.getByTestId("audit-details")).toHaveCount(0);
  expect(await page.evaluate(() => (window as unknown as Record<string, string>).__mark)).toBe(mark);
});

test("a 403 on Load more shows the no-access page and drops the rows", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 });
  await setMode(page, { audit_limit_cap: 3 });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await setMode(page, { mode: "forbidden" });
  await page.getByTestId("audit-load-more").click();
  await expect(page.getByTestId("audit-no-access")).toBeVisible();
  await expect(page.getByTestId("audit-entry")).toHaveCount(0);
});

test("a 403 while saving the period shows the no-access page and closes the dialog", async ({ page }) => {
  await open(page);
  await page.getByTestId("audit-retention-change").click();
  await page.getByTestId("audit-retention-days").fill("90");
  await page.getByTestId("audit-retention-dialog").getByRole("button", { name: "Save" }).click();
  await expect(page.getByTestId("audit-retention-confirm")).toBeVisible();
  await setMode(page, { mode: "forbidden" });
  await page.getByTestId("audit-retention-confirm").getByRole("button", { name: "Shorten and delete older entries" }).click();
  await expect(page.getByTestId("audit-no-access")).toBeVisible();
  await expect(page.getByTestId("audit-retention-confirm")).toHaveCount(0);
  await expect(page.getByTestId("audit-entry")).toHaveCount(0);
});

test("a reopening while a 403 probe is still under way shares it; the next opening asks again", async ({ page }) => {
  // The documented sharing in auditAccess: a probe still under way is shared
  // by the next opening, so that opening keeps the refusal. The opening after
  // it, once the probe has settled, asks again and shows the entry.
  let calls = 0;
  let release!: () => void;
  const gate = new Promise<void>((res) => { release = res; });
  await page.route("**/v1/audit-log/settings", async (route) => {
    calls++;
    if (calls === 2) await gate; // hold the 403 while the role comes back
    if (calls === 2) await route.fulfill({ status: 403, contentType: "application/json", body: JSON.stringify({ error: { code: "forbidden", message: "only admins may read the audit log" } }) });
    else await route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ retention_days: 365 }) });
  });
  await page.goto(`/?daemon=${DAEMON}#/`); // keep the mock healthy for the app start
  await expect(page.getByTestId("connection-switcher")).toBeVisible();
  await openAppMenu(page);
  await expect(page.getByTestId("nav-audit-log")).toBeVisible();
  await closeAppMenu(page);
  await openAppMenu(page); // second opening: the 403 probe, held under way
  await expect.poll(() => calls).toBe(2);
  await closeAppMenu(page);
  // The role is given back while the 403 is still under way, and the menu is
  // opened again: this opening shares the held probe, asking nothing new.
  await openAppMenu(page);
  expect(calls).toBe(2);
  release();
  await expect(page.getByTestId("nav-audit-log")).toHaveCount(0);
  await closeAppMenu(page);
  // The next opening, after the probe has settled, asks again and shows it.
  await openAppMenu(page);
  await expect(page.getByTestId("nav-audit-log")).toBeVisible();
  await expect.poll(() => calls).toBe(3);
});

test("the admin role removed then given back between menu openings is asked again", async ({ page }) => {
  const hits: string[] = [];
  page.on("request", (r) => { if (r.url().includes("/v1/audit-log/settings")) hits.push(r.url()); });
  await page.goto(`/?daemon=${DAEMON}#/`); // keep the mock healthy for the app start
  await expect(page.getByTestId("connection-switcher")).toBeVisible();
  await openAppMenu(page);
  await expect(page.getByTestId("nav-audit-log")).toBeVisible();
  await closeAppMenu(page);
  await setMode(page, { mode: "forbidden" });
  await openAppMenu(page);
  await expect.poll(() => hits.length).toBe(2);
  // The menu is drawn and still shows the former (yes) answer until the 403
  // arrives: absence here proves the answer has landed, so the next opening
  // asks again instead of sharing the in-flight probe.
  await expect(page.getByTestId("nav-audit-log")).toHaveCount(0);
  await closeAppMenu(page);
  await setMode(page, { mode: "ok" });
  await openAppMenu(page);
  await expect(page.getByTestId("nav-audit-log")).toBeVisible();
  await expect.poll(() => hits.length).toBe(3);
});

test("a late settings answer from a former sign-in changes nothing", async ({ page }) => {
  let settingsCalls = 0;
  await page.route("**/v1/audit-log/settings", async (route) => {
    settingsCalls++;
    await new Promise((r) => setTimeout(r, 1200));
    await route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ retention_days: 365 }) });
  });
  let search401 = true;
  await page.route("**/v1/audit-log/search", async (route) => {
    if (search401) { search401 = false; await route.fulfill({ status: 401, contentType: "application/json", body: JSON.stringify({ error: { code: "not_signed_in", message: "sign in again" } }) }); }
    else await route.continue();
  });
  await page.goto(`/?daemon=${DAEMON}#/`); // keep the mock healthy for the app start
  await expect(page.getByTestId("connection-switcher")).toBeVisible();
  const firstSettings = page.waitForResponse((r) => r.url().includes("/v1/audit-log/settings"));
  await openAppMenu(page);
  await expect.poll(() => settingsCalls).toBe(1);
  await closeAppMenu(page);
  // The sign-in ends while the settings answer is still under way.
  await page.evaluate(() => { location.hash = "#/audit-log"; });
  await expect(page.getByTestId("auth-expired-banner")).toBeVisible();
  // The late answer arrives; it belongs to the former sign-in. Wait until
  // it has been worked in, or the next opening would share the probe.
  await settle(page, await firstSettings);
  await openAppMenu(page);
  await expect(page.getByTestId("nav-audit-log")).toHaveCount(0);
  await expect.poll(() => settingsCalls).toBe(2);
  await expect(page.getByTestId("nav-audit-log")).toBeVisible();
});

test("a late page of entries from a former sign-in does not land", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 });
  await setMode(page, { audit_limit_cap: 3, audit_delay_ms: 1500 });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  // Only the Load more request carries a cursor; a filter change must not satisfy this.
  const latePage = page.waitForResponse((r) => r.url().includes("/v1/audit-log/search") && r.request().method() === "POST" && r.request().postDataJSON()?.before !== undefined);
  await page.getByTestId("audit-load-more").click();
  await expect(page.getByTestId("audit-load-more")).toBeDisabled();
  // The sign-in ends before the second page arrives.
  await setMode(page, { mode: "unauthorized", audit_delay_ms: 0 });
  await page.getByTestId("audit-order").click();
  await page.getByRole("option", { name: "Oldest first" }).click();
  await expect(page.getByTestId("auth-expired-banner")).toBeVisible();
  // Sign in again first, while the delayed page is still in flight: only
  // the new sign-in's rows appear, nothing carried over.
  await setMode(page, { mode: "ok", audit_limit_cap: 3, audit_delay_ms: 0 });
  await page.getByTestId("sign-in-again").click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await expect(page.getByTestId("audit-entry").first()).toHaveAttribute("data-seq", "49");
  // The delayed page arrives as data, after the new sign-in's load: it must
  // be dropped, not appended to the new sign-in's rows.
  await settle(page, await latePage);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await expect(page.getByTestId("audit-entry").first()).toHaveAttribute("data-seq", "49");
});

test("while signed out the audit page makes no further requests", async ({ page }) => {
  let searches = 0;
  page.on("request", (r) => { if (r.url().includes("/v1/audit-log/search")) searches++; });
  await setMode(page, { mode: "unauthorized" });
  await open(page);
  await expect(page.getByTestId("auth-expired-banner")).toBeVisible();
  const afterBanner = searches;
  expect(afterBanner).toBeGreaterThan(0);
  await page.waitForTimeout(2000);
  expect(searches).toBe(afterBanner);
});

async function spawnSecondDaemon(page: Page) {
  const { spawn } = await import("node:child_process");
  const child = spawn("node", ["mock/daemon.mjs", "--port", "7521", "--quiet"], { cwd: process.cwd(), stdio: "ignore" });
  for (let i = 0; i < 60; i++) {
    try { if ((await fetch("http://127.0.0.1:7521/v1/health")).ok) break; } catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 250));
  }
  return child;
}

test("a retention save answered after a connection switch sends no old filter to the new Quark", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 });
  const child = await spawnSecondDaemon(page);
  try {
    await fetch("http://127.0.0.1:7521/mock/audit-mode", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ audit_limit_cap: 3 }) });
    // Move the hash so this connection's last route is recorded as the audit page.
    await page.goto("/?daemon=http://127.0.0.1:7521#/about");
    await page.evaluate(() => { location.hash = "#/audit-log"; });
    await expect(page.getByTestId("audit-entry")).toHaveCount(3);
    const leaked: unknown[] = [];
    page.on("request", (r) => {
      if (r.url().includes("7521/v1/audit-log/search")) {
        const b = r.postDataJSON?.() as Record<string, unknown> | undefined;
        if (b && ("issuer" in b || "subject" in b || "target_kind" in b || "target_id" in b)) leaked.push(b);
      }
    });
    // First Quark: person filter set, retention save delayed.
    await page.goto("/?daemon=http://127.0.0.1:7392#/audit-log");
    await page.getByTestId("audit-entry").filter({ hasText: "Set a secret" }).click();
    await expect(page.getByTestId("audit-details")).toBeVisible();
    await page.getByTestId("audit-only-person").click();
    await expect(page.getByTestId("audit-chip-person")).toBeVisible();
    await page.getByTestId("audit-retention-change").click();
    await page.getByTestId("audit-retention-days").fill("90");
    await page.getByTestId("audit-retention-dialog").getByRole("button", { name: "Save" }).click();
    await expect(page.getByTestId("audit-retention-confirm")).toBeVisible();
    // Delay only the save: the switch takes a few seconds, so the PUT must
    // still be under way when the switch completes.
    await setMode(page, { audit_delay_ms: 5000 });
    const saveAnswer = page.waitForResponse((r) => r.url().includes("7392/v1/audit-log/settings") && r.request().method() === "PUT");
    await page.getByTestId("audit-retention-confirm").getByRole("button", { name: "Shorten and delete older entries" }).click();
    // Switch before the delayed save answer arrives. DOM clicks, not
    // Playwright clicks: the open retention Dialog is modal, so actionability
    // would wait for the overlay to clear, i.e. for the save to land.
    await page.getByTestId("connection-switcher").evaluate((el) => {
      for (const t of ["pointerdown", "pointerup", "click"] as const) (el as HTMLElement).dispatchEvent(new PointerEvent(t, { bubbles: true, cancelable: true }));
    });
    const switched = page.waitForResponse((r) => r.url().includes("7521/v1/audit-log/search"));
    await page.getByTestId("ui-menu").getByTestId("connection-daemon:http://127.0.0.1:7521").evaluate((el) => {
      for (const t of ["pointerdown", "pointerup", "click"] as const) (el as HTMLElement).dispatchEvent(new PointerEvent(t, { bubbles: true, cancelable: true }));
    });
    await switched; // the new Quark really serves the page before the save lands
    await expect(page.getByTestId("audit-entry")).toHaveCount(3);
    // Wait until the save has been worked in: only then would a forbidden
    // reload with the old filter reach the new Quark.
    await settle(page, await saveAnswer);
    expect(leaked).toEqual([]);
  } finally { child.kill("SIGTERM"); }
});

test("a retention save answered after a connection switch sends no old target filter to the new Quark", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 });
  const child = await spawnSecondDaemon(page);
  try {
    await fetch("http://127.0.0.1:7521/mock/audit-mode", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ audit_limit_cap: 3 }) });
    // Move the hash so this connection's last route is recorded as the audit page.
    await page.goto("/?daemon=http://127.0.0.1:7521#/about");
    await page.evaluate(() => { location.hash = "#/audit-log"; });
    await expect(page.getByTestId("audit-entry")).toHaveCount(3);
    const leaked: unknown[] = [];
    page.on("request", (r) => {
      if (r.url().includes("7521/v1/audit-log/search")) {
        const b = r.postDataJSON?.() as Record<string, unknown> | undefined;
        if (b && ("issuer" in b || "subject" in b || "target_kind" in b || "target_id" in b)) leaked.push(b);
      }
    });
    await page.goto("/?daemon=http://127.0.0.1:7392#/audit-log");
    await page.getByTestId("audit-entry").filter({ hasText: "Set a credential" }).click();
    await expect(page.getByTestId("audit-details")).toBeVisible();
    await page.getByTestId("audit-only-target").click();
    await expect(page.getByTestId("audit-chip-target")).toBeVisible();
    await page.getByTestId("audit-retention-change").click();
    await page.getByTestId("audit-retention-days").fill("90");
    await page.getByTestId("audit-retention-dialog").getByRole("button", { name: "Save" }).click();
    await expect(page.getByTestId("audit-retention-confirm")).toBeVisible();
    // Delay only the save: the switch takes a few seconds, so the PUT must
    // still be under way when the switch completes.
    await setMode(page, { audit_delay_ms: 5000 });
    const saveAnswer = page.waitForResponse((r) => r.url().includes("7392/v1/audit-log/settings") && r.request().method() === "PUT");
    await page.getByTestId("audit-retention-confirm").getByRole("button", { name: "Shorten and delete older entries" }).click();
    // Switch before the delayed save answer arrives (DOM clicks: the open
    // retention Dialog is modal, see the first test).
    await page.getByTestId("connection-switcher").evaluate((el) => {
      for (const t of ["pointerdown", "pointerup", "click"] as const) (el as HTMLElement).dispatchEvent(new PointerEvent(t, { bubbles: true, cancelable: true }));
    });
    const switched = page.waitForResponse((r) => r.url().includes("7521/v1/audit-log/search"));
    await page.getByTestId("ui-menu").getByTestId("connection-daemon:http://127.0.0.1:7521").evaluate((el) => {
      for (const t of ["pointerdown", "pointerup", "click"] as const) (el as HTMLElement).dispatchEvent(new PointerEvent(t, { bubbles: true, cancelable: true }));
    });
    await switched; // the new Quark really serves the page before the save lands
    await expect(page.getByTestId("audit-entry")).toHaveCount(3);
    // Wait until the save has been worked in: only then would a forbidden
    // reload with the old filter reach the new Quark.
    await settle(page, await saveAnswer);
    expect(leaked).toEqual([]);
  } finally { child.kill("SIGTERM"); }
});

test("a hole above the pruned checkpoint shows a missing line, and a filter hides it", async ({ page }) => {
  await setMode(page, { audit_missing: [48] });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(8);
  const missing = page.getByTestId("audit-missing");
  await expect(missing).toHaveCount(1);
  await expect(missing).toContainText("1 entry is missing here. It was not deleted by age.");
  // The line sits between seq 49 and seq 47, inside the list:
  // header row, entry 49, the line, entry 47.
  const rows = page.getByTestId("audit-list").locator("li");
  await expect(rows.nth(2)).toHaveAttribute("data-testid", "audit-missing");
  expect(await rows.nth(1).getByTestId("audit-entry").getAttribute("data-seq")).toBe("49");
  expect(await rows.nth(3).getByTestId("audit-entry").getAttribute("data-seq")).toBe("47");
  // A filtered list has holes of its own: no line.
  await page.getByTestId("audit-filter-action").click();
  await page.getByRole("option", { name: "Secret actions" }).click();
  await expect(page.getByTestId("audit-missing")).toHaveCount(0);
});

test("pruned null still shows the missing line, counted in full", async ({ page }) => {
  await setMode(page, { audit_missing: [48], audit_pruned_mode: "null" });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(8);
  // Nothing was ever deleted by age, so the 40 numbers below the oldest
  // entry (41) are missing too, plus the one between 49 and 47.
  await expect(page.getByTestId("audit-missing")).toHaveCount(2);
  await expect(page.getByTestId("audit-missing").first()).toContainText("1 entry is missing here. It was not deleted by age.");
  await expect(page.getByTestId("audit-missing").last()).toContainText("40 entries are missing here. They were not deleted by age.");
  await expect(page.getByTestId("audit-pruned-note")).toHaveCount(0);
});

test("a missing start shows after the last entry, once every page is loaded", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 });
  // Demo oldest is 41; a mark of 38 leaves 39 and 40 unexplained.
  await setMode(page, { audit_limit_cap: 3, audit_pruned_max_deleted_seq: 38 });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await expect(page.getByTestId("audit-missing")).toHaveCount(0);
  await page.getByTestId("audit-load-more").click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(6);
  await expect(page.getByTestId("audit-missing")).toHaveCount(0);
  await page.getByTestId("audit-load-more").click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(9);
  await expect(page.getByTestId("audit-load-more")).toHaveCount(0);
  const missing = page.getByTestId("audit-missing");
  await expect(missing).toHaveCount(1);
  await expect(missing).toContainText("2 entries are missing here. They were not deleted by age.");
  // After the last entry (seq 41).
  const rows = page.getByTestId("audit-list").locator("li");
  await expect(rows.last()).toHaveAttribute("data-testid", "audit-missing");
});

test("a missing start shows before the first entry, oldest first", async ({ page }) => {
  await setMode(page, { audit_pruned_max_deleted_seq: 38 });
  await open(page);
  await expect(page.getByTestId("audit-missing")).toHaveCount(0);
  await page.getByTestId("audit-order").click();
  await page.getByRole("option", { name: "Oldest first" }).click();
  await expect(page.getByTestId("audit-entry").first()).toHaveAttribute("data-seq", "41");
  const missing = page.getByTestId("audit-missing");
  await expect(missing).toHaveCount(1);
  await expect(missing).toContainText("2 entries are missing here. They were not deleted by age.");
  // Below the header row, before the first entry.
  const rows = page.getByTestId("audit-list").locator("li");
  await expect(rows.nth(1)).toHaveAttribute("data-testid", "audit-missing");
  expect(await rows.nth(2).getByTestId("audit-entry").getAttribute("data-seq")).toBe("41");
});

test("a missing start shows nothing with a filter", async ({ page }) => {
  await setMode(page, { audit_pruned_max_deleted_seq: 38 });
  await open(page);
  await expect(page.getByTestId("audit-missing")).toHaveCount(0);
  await page.getByTestId("audit-filter-action").click();
  await page.getByRole("option", { name: "Secret actions" }).click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await expect(page.getByTestId("audit-missing")).toHaveCount(0);
});

test("an absent pruned field shows no missing line", async ({ page }) => {
  await setMode(page, { audit_missing: [48], audit_pruned_mode: "absent" });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(8);
  await expect(page.getByTestId("audit-missing")).toHaveCount(0);
  await expect(page.getByTestId("audit-pruned-note")).toHaveCount(0);
});

test("a hole across a page boundary shows once the older page loads", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 500 });
  await setMode(page, { audit_limit_cap: 3, audit_missing: [46] });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await expect(page.getByTestId("audit-missing")).toHaveCount(0);
  await page.getByTestId("audit-load-more").click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(6);
  const missing = page.getByTestId("audit-missing");
  await expect(missing).toHaveCount(1);
  await expect(missing).toContainText("1 entry is missing here. It was not deleted by age.");
  const seqs = await page.getByTestId("audit-entry").evaluateAll((els) => els.map((e) => e.getAttribute("data-seq")));
  expect(seqs).toEqual(["49", "48", "47", "45", "44", "43"]);
});

test("a hole partly below the pruned checkpoint counts only numbers above it", async ({ page }) => {
  // 44 and 45 are at or below the checkpoint, so only 46 is counted.
  await setMode(page, { audit_missing: [44, 45, 46], audit_pruned_max_deleted_seq: 45 });
  await open(page);
  await expect(page.getByTestId("audit-entry")).toHaveCount(6);
  const missing = page.getByTestId("audit-missing");
  await expect(missing).toHaveCount(1);
  await expect(missing).toContainText("1 entry is missing here. It was not deleted by age.");
});

test("long person and target chips keep their remove button in view at 1024px", async ({ page }) => {
  const { findOverflows } = await import("./overflow");
  await page.setViewportSize({ width: 1024, height: 900 });
  await open(page);
  // Long person name.
  await page.getByTestId("audit-entry").filter({ hasText: "Set a secret" }).first().click();
  await expect(page.getByTestId("audit-details")).toBeVisible();
  const personButton = page.getByTestId("audit-only-person");
  if (await personButton.count()) await personButton.click();
  else await page.getByTestId("audit-only-accountable").click();
  await expect(page.getByTestId("audit-chip-person")).toBeVisible();
  let box = await page.getByTestId("audit-chip-person").getByRole("button").boundingBox();
  expect(box).not.toBeNull();
  expect(box!.x + box!.width).toBeLessThanOrEqual(1024);
  expect(await findOverflows(page, "[data-testid='audit-filter-chips']")).toEqual([]);
  await page.getByTestId("audit-chip-person").getByRole("button").click();
  await expect(page.getByTestId("audit-chip-person")).toHaveCount(0);
  // Long target id.
  await page.getByTestId("audit-entry").filter({ hasText: "Set a credential" }).click();
  await expect(page.getByTestId("audit-details")).toBeVisible();
  await page.getByTestId("audit-only-target").click();
  await expect(page.getByTestId("audit-chip-target")).toBeVisible();
  box = await page.getByTestId("audit-chip-target").getByRole("button").boundingBox();
  expect(box).not.toBeNull();
  expect(box!.x + box!.width).toBeLessThanOrEqual(1024);
  expect(await findOverflows(page, "[data-testid='audit-filter-chips']")).toEqual([]);
  await page.getByTestId("audit-chip-target").getByRole("button").click();
  await expect(page.getByTestId("audit-chip-target")).toHaveCount(0);
});
