import { expect, test } from "@playwright/test";

const open = (page: import("@playwright/test").Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);

test("Privacy shows the level, changes it in quarkd, and lists what was recorded", async ({ page }) => {
  // A build with no PostHog key (this one) sends nothing and doesn't offer Privacy in the menu.
  await open(page, "#/");
  await page.getByTestId("app-menu").click();
  await expect(page.getByTestId("nav-setup")).toBeVisible();
  await expect(page.getByTestId("nav-privacy")).toHaveCount(0);
  await page.keyboard.press("Escape");
  await open(page, "#/privacy");
  const privacy = page.getByTestId("privacy");
  await expect(privacy.getByRole("radio", { name: /^Off/ })).toBeChecked();

  await privacy.getByRole("radio", { name: /^Usage Which features/ }).click();
  await expect(privacy.getByRole("radio", { name: /^Usage Which features/ })).toBeChecked();
  // This build has no key: the reason shows, and the event is listed as not sent.
  await expect(page.getByTestId("telemetry-limit")).toContainText("no telemetry key");
  await expect(page.getByTestId("telemetry-events")).toContainText("telemetry_level_changed");
  await expect(page.getByTestId("telemetry-events")).toContainText("not sent");

  // quarkd keeps the choice.
  const r = await fetch("http://127.0.0.1:7392/v1/telemetry");
  expect((await r.json()).level).toBe("usage");
  await privacy.getByRole("radio", { name: /^Off/ }).click();
  await expect(privacy.getByRole("radio", { name: /^Off/ })).toBeChecked();
});
