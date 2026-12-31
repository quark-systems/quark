// The typed key must reach no analytics request at either level, and no
// page address: type it, save it, have a save refused, remove it, then
// check everything the fake PostHog host received and the address itself.
import { expect, test } from "@playwright/test";
import { enableTelemetry, startFakePostHog, waitForEvent, waitForFlagsRequest, type FakePostHog } from "./fakePostHog";

test.use({
  userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36",
  viewport: { width: 1400, height: 500 },
});

const DAEMON = "http://127.0.0.1:7392";
const KEY = "not-a-real-key";
let fake: FakePostHog;

test.beforeEach(async () => { fake = await startFakePostHog(); });
test.afterEach(async () => {
  await fake.close();
  await fetch(`${DAEMON}/mock/web-search-reset`, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" }).catch(() => undefined);
});

for (const level of ["usage", "content"] as const) {
  test(`the typed key reaches no analytics request at ${level}`, async ({ page }) => {
    test.setTimeout(180000);
    await enableTelemetry(page, fake, level);
    // Positive control first, like the audit test: an ordinary click must be
    // captured, so the absence of the key below is not analytics never starting.
    await page.goto(`/?daemon=${DAEMON}#/`);
    await waitForFlagsRequest(fake);
    await page.getByTestId("app-menu").click();
    await expect(page.getByTestId("nav-about")).toBeVisible();
    await page.keyboard.press("Escape");
    await waitForEvent(fake, "$autocapture", 1);
    await page.goto(`/?daemon=${DAEMON}#/dispatch`);
    await expect(page.getByTestId("dispatch-tab-websearch")).toBeVisible();
    await page.getByTestId("dispatch-tab-websearch").click();
    await expect(page.getByTestId("web-search")).toBeVisible();

    // Save the key.
    await page.getByTestId("web-search-key-tavily-input").fill(KEY);
    await page.getByTestId("web-search-key-save-tavily").click();
    await expect(page.getByTestId("web-search-key-status-tavily")).toContainText("Keychain");
    // A refused save (the server answers 422 quoting nothing usable).
    await page.route("**/v1/web-search/keys/*", async (route) => {
      if (route.request().method() === "PUT")
        return route.fulfill({ status: 422, headers: { "access-control-allow-origin": "*", "content-type": "application/json" },
          body: JSON.stringify({ error: { code: "invalid", field: "value", message: "refused" } }) });
      return route.continue();
    });
    await page.getByTestId("web-search-key-tavily-input").fill(KEY);
    await page.getByTestId("web-search-key-save-tavily").click();
    await expect(page.getByTestId("web-search-key-error-tavily")).toBeVisible();
    await page.unroute("**/v1/web-search/keys/*");
    // Remove it.
    await page.getByTestId("web-search-key-remove-tavily").click();
    await page.getByTestId("web-search-remove-dialog").getByRole("button", { name: "Remove the Tavily key" }).click();
    await expect(page.getByTestId("web-search-no-key-tavily")).toBeVisible();

    expect(fake.requests.length).toBeGreaterThan(0);
    expect(fake.allText()).not.toContain(KEY);
    expect(page.url()).not.toContain(KEY);
  });
}
