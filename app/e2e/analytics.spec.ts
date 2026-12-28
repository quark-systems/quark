import { expect, test } from "@playwright/test";
import { enableTelemetry, expectEvents, startFakePostHog, type FakePostHog } from "./fakePostHog";

const CODE = "ZZDEVCODE42";
const ADDRESS = "https://quark.example.test/pair/ZZADDRESS42";
const SECRET = "ZZHOOKSECRET42";
const HOOK_PATH = "/v1/hooks/issues/ZZHOOKPATH42";

let fake: FakePostHog;
test.beforeEach(async () => { fake = await startFakePostHog(); });
test.afterEach(async () => { await fake.close(); });

async function openConnections(page: import("@playwright/test").Page, level: "usage" | "content") {
  await enableTelemetry(page, fake, level);
  // The mock daemon has no pairing: say it does, and answer its pairing calls with invented values.
  await page.route("**/v1/health", async (route) => {
    const r = await route.fetch();
    const j = await r.json().catch(() => ({}));
    return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ ...j, capabilities: { pairing: true } }) });
  });
  await page.route("**/v1/paired-devices", (route) => route.fulfill({ status: 200, contentType: "application/json", body: "[]" }));
  await page.route("**/v1/paired-devices/codes", (route) => route.fulfill({
    status: 200, contentType: "application/json",
    body: JSON.stringify({ code: CODE, address: ADDRESS, expires_at: new Date(Date.now() + 600_000).toISOString(),
      qr: { size: 21, path: `M0 0h${CODE.length}v${CODE.length}h-21z` } }),
  }));
  await page.goto("/?daemon=http://127.0.0.1:7392#/connections/local");
  await expect(page.getByTestId("signed-in-devices")).toBeVisible();
  await expectEvents(fake, page);
}

for (const level of ["usage", "content"] as const) {
  test(`device code dialog leaves no value in usage analytics at ${level}`, async ({ page }) => {
    await openConnections(page, level);
    await page.getByTestId("device-add").click();
    const dialog = page.getByTestId("device-code");
    await expect(dialog.getByTestId("device-code-value")).toHaveText(CODE);
    await expect(dialog.getByTestId("device-qr")).toBeVisible();
    // Click the code, the QR code, its Copy button, and a neighbour (the dialog heading area).
    await dialog.getByTestId("device-code-value").click();
    await dialog.getByTestId("device-qr").click();
    await dialog.getByRole("button", { name: "Copy address" }).click().catch(() => {});
    await dialog.locator("[role=dialog]").first().click({ position: { x: 8, y: 8 } }).catch(() => {});
    await page.keyboard.press("Escape");
    await page.waitForTimeout(600);
    const text = fake.text();
    expect(text.length).toBeGreaterThan(0);
    expect(text).not.toContain(CODE);
    expect(text).not.toContain(ADDRESS);
    expect(text).not.toContain("ZZADDRESS42");
    expect(text).not.toContain("$snapshot");
    expect(fake.requests.some((r) => r.path.startsWith("/s/"))).toBe(false);
  });

  test(`webhook secret leaves no value in usage analytics at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.route("**/v1/projects/quark/issue-tracking", (route) => route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({ provider: "github", github: { repository: "acme/web" }, decisions: "off" }),
    }));
    await page.route("**/issue-tracking:hook", (route) => route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({ path: HOOK_PATH, secret: SECRET, how: "Add a webhook" }),
    }));
    await page.goto("/?daemon=http://127.0.0.1:7392#/p/quark/settings/connections/issue-tracking");
    await expect(page.getByTestId("setting-issue-tracking")).toBeVisible();
    await page.getByText("Webhook", { exact: true }).click();
    await page.getByTestId("issue-tracking-webhook-make").click();
    await expect(page.getByTestId("issue-tracking-webhook-secret")).toHaveValue(SECRET);
    await page.getByTestId("issue-tracking-webhook-secret").click();
    await page.getByTestId("issue-tracking-webhook-path").click();
    await page.waitForTimeout(600);
    expect(fake.requests.length).toBeGreaterThan(0);
    const text = fake.text();
    expect(text).not.toContain(SECRET);
    expect(text).not.toContain("ZZHOOKPATH42");
    expect(text).not.toContain("$snapshot");
  });

  test(`page addresses keep no ids or query values at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392&connection=ZZCONNECTION42#/p/prj_ZZPROJECT42/work");
    await expectEvents(fake, page);
    await page.waitForTimeout(500);
    const text = fake.text();
    expect(text).not.toContain("ZZCONNECTION42");
    expect(text).not.toContain("prj_ZZPROJECT42");
    expect(text).not.toContain("connection=");
    expect(text).not.toContain("$snapshot");
  });
}
