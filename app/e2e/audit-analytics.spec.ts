// The audit page left out of usage analytics, proved by what really arrives
// at a fake PostHog host: an ordinary click on an ordinary screen must
// arrive ($autocapture, batched every few seconds), and nothing from the
// audit page — list, details drawer, retention and confirm dialogs, person
// chips, Load more, an error, or leaving the page — may appear in anything
// the host receives (events, config and flags requests alike). Invented
// mock people only; test data never goes to the real PostHog host.
import { expect, test } from "@playwright/test";
import { enableTelemetry, startFakePostHog, waitForEvent, waitForFlagsRequest, type FakePostHog } from "./fakePostHog";

const DAEMON = "http://127.0.0.1:7392";
const SECRETS = [
  "user-ada", "user-grace", "ada@example.test", "grace@example.test",
  "only-email@example.test", "very-long-name@example.test",
  "id.example.test", "sec_hf0001", "retention:365->90",
  "Ada Lovelace", "Grace Hopper", "A Very Long Name",
  "Quark MVP", "Website refresh",
];

test.use({
  userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36",
  viewport: { width: 1400, height: 500 }, // short: the scroll sentinel must not auto-load
});

let fake: FakePostHog;
test.beforeEach(async () => { fake = await startFakePostHog(); });
test.afterEach(async () => {
  await fake.close();
  await fetch(`${DAEMON}/mock/audit-reset`, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" }).catch(() => undefined);
});

const post = async (body: object) => {
  const r = await fetch(`${DAEMON}/mock/audit-mode`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  expect(r.ok).toBe(true);
};

for (const level of ["usage", "content"] as const) {
  test(`audit page sends nothing to usage analytics at ${level}`, async ({ page }) => {
    test.setTimeout(180000);
    await fetch(`${DAEMON}/mock/audit-reset`, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" });
    await enableTelemetry(page, fake, level);

    // Positive control, before: an ordinary click on an ordinary screen.
    // Wait for the flags request first: posthog starts asynchronously,
    // and a click before that would not be captured at all.
    await page.goto(`/?daemon=${DAEMON}#/`);
    await waitForFlagsRequest(fake);
    await page.getByTestId("app-menu").click();
    await expect(page.getByTestId("nav-about")).toBeVisible(); // menu drawn before Escape
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("nav-about")).toHaveCount(0); // menu closed before leaving
    await waitForEvent(fake, "$autocapture", 1);

    // The audit page: list, details drawer, person chip, Load more, an
    // error, retention dialog and its confirmation.
    await post({ audit_limit_cap: 3 });
    await page.goto(`/?daemon=${DAEMON}#/audit-log`);
    await expect(page.getByTestId("audit-entry")).toHaveCount(3);
    // The Select option lists are drawn in a portal: choosing here must
    // not send the option text either.
    await page.getByTestId("audit-filter-action").click();
    await page.getByRole("option", { name: "Secret actions" }).click();
    await page.getByTestId("audit-filter-result").click();
    await page.getByRole("option", { name: "Failed" }).click();
    await page.getByTestId("audit-filter-project").click();
    await page.getByRole("option", { name: "Quark MVP" }).click();
    await page.getByTestId("audit-order").click();
    await page.getByRole("option", { name: "Oldest first" }).click();
    await expect(page.getByTestId("audit-entry")).toHaveCount(1);
    await page.getByTestId("audit-filter-clear").click();
    await page.getByTestId("audit-order").click();
    await page.getByRole("option", { name: "Newest first" }).click();
    await expect(page.getByTestId("audit-entry")).toHaveCount(3);
    await page.getByTestId("audit-entry").filter({ hasText: "Set a secret" }).click();
    await expect(page.getByTestId("audit-details")).toBeVisible();
    await expect(page.getByTestId("audit-details")).toContainText("user-ada");
    // Wait for the filtered list's answer before counting: the click empties
    // the list and reloads it, so a count read at once can be 0.
    const filtered = page.waitForResponse((r) => r.url().includes("/v1/audit-log/search") && r.request().method() === "POST");
    await page.getByTestId("audit-only-person").click();
    await filtered;
    await expect(page.getByTestId("audit-chip-person")).toBeVisible();
    // The answer having arrived is not the list being drawn: wait for what
    // is seen (the mock's first page under the limit of 3) before counting.
    await expect(page.getByTestId("audit-entry")).toHaveCount(3);
    const beforeMore = await page.getByTestId("audit-entry").count();
    await post({ mode: "fail" });
    await page.getByTestId("audit-load-more").click();
    await expect(page.getByTestId("audit-load-more-error")).toBeVisible();
    await expect(page.getByTestId("audit-entry")).toHaveCount(beforeMore);
    await post({ mode: "ok" });
    await page.getByTestId("audit-load-more-error").getByRole("button", { name: "Try again" }).click();
    await expect.poll(async () => page.getByTestId("audit-entry").count()).toBeGreaterThan(beforeMore);
    await page.getByTestId("audit-retention-change").click();
    await page.getByTestId("audit-retention-days").fill("90");
    await page.getByTestId("audit-retention-dialog").getByRole("button", { name: "Save" }).click();
    await expect(page.getByTestId("audit-retention-confirm")).toBeVisible();
    await page.keyboard.press("Escape");

    // Positive control, after: leaving the page, then another ordinary click.
    await page.goto(`/?daemon=${DAEMON}#/about`);
    await page.getByTestId("app-menu").click();
    await expect(page.getByTestId("nav-about")).toBeVisible(); // menu drawn before Escape
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("nav-about")).toHaveCount(0); // menu closed
    await waitForEvent(fake, "$autocapture", 2);

    const everything = fake.allText();
    expect(everything.length).toBeGreaterThan(0);
    expect(fake.requests.some((r) => /flags|decide/.test(r.path))).toBe(true);
    for (const secret of SECRETS) expect(everything).not.toContain(secret);
    expect(everything).not.toContain("audit-log/search");
  });
}
