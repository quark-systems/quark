import { expect, test, type Page } from "@playwright/test";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);

test("a waiting automatic merge is shown in the row and on the page", async ({ page }) => {
  await open(page, "#/prs");
  await expect(page.getByTestId("pr-list")).toBeVisible();
  const row = page.getByTestId("pr-row").filter({ hasText: "OpenAPI check in CI" }).first();
  await expect(row).toBeVisible();
  const wait = row.getByTestId("pr-merge-wait");
  await expect(wait).toBeVisible();
  await expect(wait).toContainText("has not answered");
  await expect(wait).toContainText("Waiting since");
  await row.click();
  await expect(page).toHaveURL(/#\/pr\/pr-1$/);
  const note = page.getByTestId("pr-merge-wait-note");
  await expect(note).toBeVisible();
  await expect(note).toContainText("has not answered");
  // The note does not disable merging by hand.
  await expect(page.getByTestId("merge")).toBeEnabled();
});
