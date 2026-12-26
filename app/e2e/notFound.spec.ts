import { expect, test } from "@playwright/test";

const open = (page: import("@playwright/test").Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);

test("an unknown address shows a not found page with a way back", async ({ page }) => {
  await open(page, "#/no-such-page");
  await expect(page.getByTestId("not-found")).toContainText("This page doesn't exist");
  await page.getByTestId("not-found-back").click();
  await expect(page).toHaveURL(/#\/$/);
});

test("a deep link that exists still opens its page", async ({ page }) => {
  await open(page, "#/about");
  await expect(page.getByTestId("about")).toBeVisible();
});
