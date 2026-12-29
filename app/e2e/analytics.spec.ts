import { expect, test } from "@playwright/test";
import { countText, enableTelemetry, installTelemetryState, startFakePostHog, waitForEvent, waitForFlagsRequest, waitForText, type FakePostHog } from "./fakePostHog";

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
  await waitForEvent(fake, "$pageview");
}

for (const level of ["usage", "content"] as const) {
  // Proof this test can fail: with ph-no-capture removed from SecretBox/CopyField it
  // fails at `content`, leaking the address.
  test(`device code dialog leaves no value in usage analytics at ${level}`, async ({ page }) => {
    await openConnections(page, level);
    // A harmless click first, and wait for its $autocapture event, so the protected
    // clicks below are bracketed by events that have really been sent.
    await page.getByTestId("device-add").click();
    await waitForEvent(fake, "$autocapture", 1);
    const dialog = page.getByTestId("device-code");
    await expect(dialog.getByTestId("device-code-value")).toHaveText(CODE);
    await expect(dialog.getByTestId("device-qr")).toBeVisible();
    // Click the code, the QR code, its Copy button, and a neighbour (the dialog heading area).
    await dialog.getByTestId("device-code-value").click();
    await dialog.getByTestId("device-qr").click();
    await dialog.getByRole("button", { name: "Copy address" }).click();
    await dialog.getByText("Sign in a device", { exact: true }).click();
    await dialog.getByRole("button", { name: "Done" }).click();
    await page.getByTestId("signed-in-devices").getByText("Signed-in devices").click();
    await waitForEvent(fake, "$autocapture", 2);
    const text = fake.allText();
    expect(text.length).toBeGreaterThan(0);
    expect(text).not.toContain(CODE);
    expect(text).not.toContain(ADDRESS);
    expect(text).not.toContain("ZZADDRESS42");
    expect(text).not.toContain("$snapshot");
    expect(fake.requests.some((r) => r.path.startsWith("/s/"))).toBe(false);
  });

  // Note: this test passes even with ph-no-capture removed from SecretBox/CopyField
  // (checked at `content`): clicking the read-only inputs sends no value on its own.
  // It is a regression check, not proof the mark is what protects the webhook.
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
    await waitForEvent(fake, "$pageview");
    await page.getByText("Webhook", { exact: true }).click();
    await waitForEvent(fake, "$autocapture", 1);
    await page.getByTestId("issue-tracking-webhook-make").click();
    await expect(page.getByTestId("issue-tracking-webhook-secret")).toHaveValue(SECRET);
    await page.getByTestId("issue-tracking-webhook-secret").click();
    await page.getByTestId("issue-tracking-webhook-path").click();
    await page.getByText("Webhook", { exact: true }).click();
    await waitForEvent(fake, "$autocapture", 2);
    expect(fake.requests.length).toBeGreaterThan(0);
    const text = fake.allText();
    expect(text).not.toContain(SECRET);
    expect(text).not.toContain("ZZHOOKPATH42");
    expect(text).not.toContain("$snapshot");
  });

  test(`page addresses keep no ids or query values at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392&connection=ZZCONNECTION42#/p/prj_ZZPROJECT42/work");
    await waitForEvent(fake, "$pageview");
    const text = fake.allText();
    expect(text).not.toContain("ZZCONNECTION42");
    expect(text).not.toContain("prj_ZZPROJECT42");
    expect(text).not.toContain("connection=");
    expect(text).not.toContain("$snapshot");
  });

  test(`the very first request is clean on a fresh profile at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392&connection=ZZFIRST42#/p/prj_ZZFIRST42/work");
    await waitForEvent(fake, "$pageview");
    expect(fake.requests.length).toBeGreaterThan(0);
    const first = `${fake.requests[0].path}\n${fake.requests[0].raw}\n${fake.requests[0].body}`;
    expect(first).not.toContain("ZZFIRST42");
    const flags = await waitForFlagsRequest(fake);
    expect(`${flags.path}\n${flags.raw}\n${flags.body}`).not.toContain("ZZFIRST42");
    expect(first).not.toContain("connection=");
    expect(fake.allText()).not.toContain("ZZFIRST42");
    await expect.poll(() => page.evaluate(() => Object.values(localStorage).join("\n"))).not.toContain("ZZFIRST42");
  });

  test(`a referrer with an id and a query is clean at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto(`${fake.url}/referrer?connection=ZZREF42#/p/prj_ZZREF42/work`);
    await page.goto("/?daemon=http://127.0.0.1:7392#/p/quark");
    await waitForEvent(fake, "$pageview");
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
    await waitForEvent(fake, "$pageview");
    expect(fake.requests.length).toBeGreaterThan(0);
    const first = `${fake.requests[0].path}\n${fake.requests[0].raw}\n${fake.requests[0].body}`;
    expect(first).not.toContain("ZZOLD42");
    const flags = await waitForFlagsRequest(fake);
    expect(`${flags.path}\n${flags.raw}\n${flags.body}`).not.toContain("ZZOLD42");
    expect(fake.allText()).not.toContain("ZZOLD42");
    await expect.poll(() => page.evaluate(() => Object.values(localStorage).join("\n"))).not.toContain("ZZOLD42");
  });

  test(`heatmap data arrives with a clean key at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392#/p/quark");
    await waitForEvent(fake, "$pageview");
    for (let i = 0; i < 5; i++) { await page.mouse.move(200 + i * 40, 200 + i * 20); await page.getByTestId("connection").click(); }
    await waitForEvent(fake, "$$heatmap");
    expect(fake.text()).toContain("$heatmap_data");
    expect(fake.text()).toContain("#/p/:id");
    expect(fake.text()).not.toContain("#/p/quark");
  });

  test(`changing the level while the app is open keeps addresses clean at ${level}`, async ({ page }) => {
    await installTelemetryState(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392&connection=ZZLEVEL42#/privacy");
    await expect(page.getByTestId("privacy")).toBeVisible();
    await waitForEvent(fake, "$pageview");
    await page.evaluate(() => { (window as any).__same = true; });
    const privacy = page.getByTestId("privacy");
    const radio = (l: string) => privacy.getByRole("radio", { name: l === "content" ? /^Usage and content/ : l === "usage" ? /^Usage Which/ : /^Off/ });
    const other = level === "usage" ? "content" : "usage";
    // To the other sending level, through the radio only.
    await radio(other).click();
    await expect(radio(other)).toBeChecked();
    let before = countText(fake, `"telemetry_level":"${other}"`);
    await privacy.getByTestId("telemetry-refresh").click();
    await waitForText(fake, `"telemetry_level":"${other}"`, before + 1);
    // To off, through the radio only: after a batch interval, no new event arrives.
    await radio("off").click();
    await expect(radio("off")).toBeChecked();
    // Let the batch holding anything captured before opting out flush, then snapshot.
    await page.waitForTimeout(4000);
    const eventsBeforeOff = countText(fake, '"event":');
    await privacy.getByTestId("telemetry-refresh").click();
    await page.waitForTimeout(3500);
    expect(countText(fake, '"event":')).toBe(eventsBeforeOff);
    // Back to the starting level, through the radio only.
    await radio(level).click();
    await expect(radio(level)).toBeChecked();
    before = countText(fake, `"telemetry_level":"${level}"`);
    await privacy.getByTestId("telemetry-refresh").click();
    await waitForText(fake, `"telemetry_level":"${level}"`, before + 1);
    // The page was never reloaded.
    expect(await page.evaluate(() => (window as any).__same)).toBe(true);
    expect(fake.allText()).not.toContain("ZZLEVEL42");
    expect(fake.allText()).not.toContain("prj_ZZLEVEL42");
  });

  test(`an error's message is dropped at ${level === "usage" ? "usage" : "content"} but its type and stack stay`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392#/p/quark");
    await waitForEvent(fake, "$pageview");
    await page.evaluate(() => {
      // Uncaught: posthog-js captures it as an $exception event.
      setTimeout(() => { throw new Error("cannot open /Users/zzfake/notes.md and no task tsk_ZZEXC42 in project prj_ZZEXC42"); }, 0);
    });
    await waitForEvent(fake, "$exception");
    const text = fake.allText();
    if (level === "usage") {
      expect(text).not.toContain("/Users/zzfake");
      expect(text).not.toContain("tsk_ZZEXC42");
      expect(text).not.toContain("cannot open");
    } else {
      expect(text).toContain("/Users/zzfake/notes.md");
      expect(text).toContain("tsk_ZZEXC42");
    }
    expect(text).toContain("$exception_list");
    expect(text).toContain('"type":"Error"');
  });

  test(`app_action routes a short repo name to :id at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    const created = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects", {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ name: "Repo action", repos: [{ url: "https://github.com/acme/web.git" }], agent_config: { harness: "claude-code" } }),
    })).json());
    await page.goto(`/?daemon=http://127.0.0.1:7392#/p/${created.id}/settings/repositories`);
    const repos = page.getByTestId("project-repos");
    await expect(repos).toBeVisible();
    await waitForEvent(fake, "$pageview");
    await repos.getByRole("button", { name: "Remove acme/web" }).click();
    await waitForEvent(fake, "app_action");
    expect(fake.text()).toMatch(/"route":"\/v1\/projects\/[^"]*\/repos\/:id"/);
    expect(fake.text()).not.toContain("/repos/web");
  });

  test(`a second visit and a level change keep the stored address clean at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    await page.goto("/?daemon=http://127.0.0.1:7392&connection=ZZVISIT42#/p/prj_ZZVISIT42/work");
    await waitForEvent(fake, "$pageview");
    // Second visit, same storage: wait for its $pageview, not a fixed delay.
    await page.reload();
    await waitForEvent(fake, "$pageview", 2);
    expect(fake.allText()).not.toContain("ZZVISIT42");
    // Change the level and back, same storage.
    const other = level === "usage" ? "content" : "usage";
    await enableTelemetry(page, fake, other);
    await page.reload();
    await waitForEvent(fake, "$pageview", 3);
    await enableTelemetry(page, fake, level);
    await page.reload();
    await waitForEvent(fake, "$pageview", 4);
    expect(fake.requests.length).toBeGreaterThan(0);
    expect(fake.allText()).not.toContain("ZZVISIT42");
    await expect.poll(() => page.evaluate(() => Object.values(localStorage).join("\n"))).not.toContain("ZZVISIT42");
  });
}
