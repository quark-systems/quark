import { expect, test, type Page } from "@playwright/test";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);

// servePrWaiting leaves a route handler that may still be in flight when a test
// ends (the app can ask for pull requests again at any moment). Unrouting it
// with ignoreErrors stops a late res.json() on a disposed response from
// failing an otherwise passing test.
test.afterEach(async ({ page }) => {
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

// The demo daemon is shared by the whole run, and app.spec.ts merges this pull request, so
// each test serves it as open again with the wait it is about.
async function servePrWaiting(page: Page, merge_wait: Record<string, string>) {
  const waiting = { state: "open", merged_at: null, closed_at: null, merge_wait };
  await page.route("**/v1/pull-requests**", async (route) => {
    if (!/v1\/pull-requests(\/pr-1)?$/.test(route.request().url())) {
      await route.continue();
      return;
    }
    const res = await route.fetch();
    const body = await res.json();
    for (const pr of Array.isArray(body) ? body : [body]) if (pr.id === "pr-1") Object.assign(pr, waiting);
    await route.fulfill({ response: res, json: body });
  });
}

test("a waiting automatic merge is shown in the row and on the page", async ({ page }) => {
  await servePrWaiting(page, {
    kind: "unanswered_message",
    text: "A message to the worker is still unanswered. It merges once the worker answers, or you can merge by hand.",
    since: new Date(Date.now() - 12 * 60000).toISOString(),
    head_sha: "9f1e2d3c4b",
  });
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
  await servePrWaiting(page, refused);
  await open(page, "#/prs");
  const row = page.getByTestId("pr-row").filter({ hasText: "OpenAPI check in CI" }).first();
  const wait = row.getByTestId("pr-merge-wait");
  await expect(wait).toBeVisible();
  await expect(wait).toContainText("Quark can't merge this by itself");
  await expect(wait).toContainText("The check CI / rust failed");
  await expect(wait).toContainText("min ago");
  await expect(wait).not.toContainText("Waiting for");
  await expect(wait).toHaveAttribute("title", /Since \d\d:\d\d/);
  await row.click();
  await expect(page).toHaveURL(/#\/pr\/pr-1$/);
  const note = page.getByTestId("pr-merge-wait-note");
  await expect(note).toBeVisible();
  await expect(note).toContainText("Quark can't merge this by itself");
  await expect(note).toContainText("The check CI / rust failed");
  await expect(page.getByTestId("merge")).toBeEnabled();
});

test("a cooldown wait says when it merges, in the reader's own time", async ({ page }) => {
  const until = new Date(Date.now() + 42 * 60000).toISOString();
  await servePrWaiting(page, {
    kind: "cooldown",
    text: "Quark is waiting out the Project's 5-minute cooldown before merging. It merges automatically, or you can merge by hand.",
    since: new Date(Date.now() - 3 * 60000).toISOString(),
    until,
    head_sha: "9f1e2d3c4b",
  });
  await open(page, "#/prs");
  const row = page.getByTestId("pr-row").filter({ hasText: "OpenAPI check in CI" }).first();
  const wait = row.getByTestId("pr-merge-wait");
  await expect(wait).toBeVisible();
  await expect(wait).toContainText("Waiting: cooldown before merging");
  await expect(wait).toContainText("Merges automatically at");
  await expect(wait).toContainText(new Date(until).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }));
  await expect(wait).toHaveAttribute("title", /Merges automatically at/);
  await row.click();
  const note = page.getByTestId("pr-merge-wait-note");
  await expect(note).toBeVisible();
  await expect(note).toContainText("Merges automatically at");
  await expect(page.getByTestId("merge")).toBeEnabled();
  if (process.env.SHOTS) await page.getByTestId("pr-merge-wait-note").screenshot({ path: `${process.env.SHOTS}/merge-wait-cooldown.png` });
});

test("an unanswered review wait has its own words and no until time", async ({ page }) => {
  await servePrWaiting(page, {
    kind: "review_unanswered",
    text: "A review comment on this pull request is still unanswered. It merges once the worker answers, or you can merge by hand.",
    since: new Date(Date.now() - 8 * 60000).toISOString(),
    head_sha: "9f1e2d3c4b",
  });
  await open(page, "#/prs");
  const row = page.getByTestId("pr-row").filter({ hasText: "OpenAPI check in CI" }).first();
  const wait = row.getByTestId("pr-merge-wait");
  await expect(wait).toBeVisible();
  await expect(wait).toContainText("Waiting: a review comment is unanswered");
  await expect(wait).not.toContainText("Merges automatically at");
  await row.click();
  const note = page.getByTestId("pr-merge-wait-note");
  await expect(note).toBeVisible();
  await expect(note).toContainText("still unanswered");
  if (process.env.SHOTS) await page.getByTestId("pr-merge-wait-note").screenshot({ path: `${process.env.SHOTS}/merge-wait-review-unanswered.png` });
});
