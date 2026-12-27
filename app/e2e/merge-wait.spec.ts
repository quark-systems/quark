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
  await expect(wait).toContainText("still unanswered");
  await expect(wait).toContainText("Waiting for");
  await row.click();
  await expect(page).toHaveURL(/#\/pr\/pr-1$/);
  const note = page.getByTestId("pr-merge-wait-note");
  await expect(note).toBeVisible();
  await expect(note).toContainText("still unanswered");
  // The note does not disable merging by hand.
  await expect(page.getByTestId("merge")).toBeEnabled();
});

test("a refusal is not called a wait, in the row or on the page", async ({ page }) => {
  const refused = {
    kind: "refused",
     text: "The check CI / rust failed. Quark won't try the same commits again — fix them and push, or merge by hand.",
    since: new Date(Date.now() - 9 * 60000).toISOString(),
    head_sha: "9f1e2d3c4b",
  };
  await page.route("**/v1/pull-requests**", async (route) => {
    if (!/v1\/pull-requests(\/pr-1)?$/.test(route.request().url())) {
      await route.continue();
      return;
    }
    const res = await route.fetch();
    const body = await res.json();
    if (Array.isArray(body)) {
      for (const pr of body) if (pr.id === "pr-1") pr.merge_wait = refused;
    } else if (body.id === "pr-1") {
      body.merge_wait = refused;
    }
    await route.fulfill({ response: res, json: body });
  });
  await open(page, "#/prs");
  const row = page.getByTestId("pr-row").filter({ hasText: "OpenAPI check in CI" }).first();
  const wait = row.getByTestId("pr-merge-wait");
  await expect(wait).toBeVisible();
  await expect(wait).toContainText("Quark can't merge this by itself");
  await expect(wait).toContainText("The check CI / rust failed");
  await expect(wait).toContainText("Since");
  await expect(wait).not.toContainText("Waiting for");
  await row.click();
  await expect(page).toHaveURL(/#\/pr\/pr-1$/);
  const note = page.getByTestId("pr-merge-wait-note");
  await expect(note).toBeVisible();
  await expect(note).toContainText("Quark can't merge this by itself");
  await expect(note).toContainText("The check CI / rust failed");
  await expect(page.getByTestId("merge")).toBeEnabled();
});
