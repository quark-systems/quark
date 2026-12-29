import { expect, test } from "@playwright/test";
import { enableTelemetry, expectEvents, startFakePostHog, type FakePostHog } from "./fakePostHog";

const CODE = "ZZDEVCODE42";
const ADDRESS = "https://quark.example.test/pair/ZZADDRESS42";
const SECRET = "ZZHOOKSECRET42";
const HOOK_PATH = "/v1/hooks/issues/ZZHOOKPATH42";

test.use({ userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36" });

let fake: FakePostHog;
test.beforeEach(async () => { fake = await startFakePostHog(); });
test.afterEach(async () => { await fake.close(); });

async function openConnections(page: import("@playwright/test").Page, level: "usage" | "content") {
  await enableTelemetry(page, fake, level);
  // The mock daemon has no pairing: say it does, and answer its pairing calls with invented values.
  const HERE = "http://127.0.0.1:7392";
  await page.route(`${HERE}/v1/health`, async (route) => {
    const res = await route.fetch();
    return route.fulfill({ response: res, json: { ...await res.json(), capabilities: { pairing: true } } });
  });
  await page.route(`${HERE}/v1/paired-devices`, (route) => route.fulfill({ status: 200, contentType: "application/json", body: "[]" }));
  await page.route(`${HERE}/v1/paired-devices/codes`, (route) => route.fulfill({
    status: 200, contentType: "application/json",
    body: JSON.stringify({ code: CODE, address: ADDRESS, expires_at: new Date(Date.now() + 600_000).toISOString(),
      qr: { size: 21, path: `M0 0h${CODE.length}v${CODE.length}h-21z` } }),
  }));
  await page.goto(`/?daemon=${HERE}#/connections/${encodeURIComponent(`daemon:${HERE}`)}`);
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
    await dialog.getByText("Sign in a device", { exact: true }).click();
    await dialog.getByRole("button", { name: "Done" }).click();
    await page.waitForTimeout(600);
    const text = fake.allText();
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
    const text = fake.allText();
    expect(text).not.toContain(SECRET);
    expect(text).not.toContain("ZZHOOKPATH42");
    expect(text).not.toContain("$snapshot");
  });

  test(`page addresses keep no ids or query values at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392&connection=ZZCONNECTION42#/p/prj_ZZPROJECT42/work");
    await expectEvents(fake, page);
    await page.waitForTimeout(500);
    const text = fake.allText();
    expect(text).not.toContain("ZZCONNECTION42");
    expect(text).not.toContain("prj_ZZPROJECT42");
    expect(text).not.toContain("connection=");
    expect(text).not.toContain("$snapshot");
  });

  test(`the very first request is clean on a fresh profile at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392&connection=ZZFIRST42#/p/prj_ZZFIRST42/work");
    await expectEvents(fake, page);
    expect(fake.requests.length).toBeGreaterThan(0);
    const first = `${fake.requests[0].path}\n${fake.requests[0].raw}\n${fake.requests[0].body}`;
    expect(first).not.toContain("ZZFIRST42");
    expect(first).not.toContain("connection=");
    expect(fake.allText()).not.toContain("ZZFIRST42");
    await expect.poll(() => page.evaluate(() => Object.values(localStorage).join("\n"))).not.toContain("ZZFIRST42");
  });

  test(`a referrer with an id and a query is clean at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto(`${fake.url}/referrer?connection=ZZREF42#/p/prj_ZZREF42/work`);
    await page.goto("/?daemon=http://127.0.0.1:7392#/p/quark");
    await expectEvents(fake, page);
    await page.waitForTimeout(500);
    expect(fake.allText()).not.toContain("ZZREF42");
    await expect.poll(() => page.evaluate(() => Object.values(localStorage).join("\n"))).not.toContain("ZZREF42");
  });

  test(`a stored first address from an older version is cleaned before init at ${level}`, async ({ page }) => {
    await page.addInitScript(() => {
      localStorage.setItem("ph_phc_test_key_posthog", JSON.stringify({
        $initial_person_info: { r: "https://example.test/v1/projects/prj_ZZOLD42?connection=ZZOLD42", u: "http://127.0.0.1:1421/?daemon=http://127.0.0.1:7392&connection=ZZOLD42#/p/prj_ZZOLD42/work" },
        distinct_id: "install-test-1",
      }));
    });
    await enableTelemetry(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392#/p/quark");
    await expectEvents(fake, page);
    expect(fake.requests.length).toBeGreaterThan(0);
    const first = `${fake.requests[0].path}\n${fake.requests[0].raw}\n${fake.requests[0].body}`;
    expect(first).not.toContain("ZZOLD42");
    expect(fake.allText()).not.toContain("ZZOLD42");
    await expect.poll(() => page.evaluate(() => Object.values(localStorage).join("\n"))).not.toContain("ZZOLD42");
  });

  test(`a second visit and a level change keep the stored address clean at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392&connection=ZZVISIT42#/p/prj_ZZVISIT42/work");
    await expectEvents(fake, page);
    // Second visit, same storage.
    await page.reload();
    await page.waitForTimeout(500);
    expect(fake.allText()).not.toContain("ZZVISIT42");
    // Change the level and back, same storage.
    const other = level === "usage" ? "content" : "usage";
    await enableTelemetry(page, fake, other);
    await page.reload();
    await page.waitForTimeout(500);
    await enableTelemetry(page, fake, level);
    await page.reload();
    await page.waitForTimeout(500);
    expect(fake.requests.length).toBeGreaterThan(0);
    expect(fake.allText()).not.toContain("ZZVISIT42");
    await expect.poll(() => page.evaluate(() => Object.values(localStorage).join("\n"))).not.toContain("ZZVISIT42");
  });
}
