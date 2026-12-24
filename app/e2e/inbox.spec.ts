// The inbox (what needs you, runs, failed or finished, settled from one place) and the recap of what
// happened while you were away.
import { expect, test, type Page } from "@playwright/test";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);

test("inbox: lanes across projects, filters, last steps, and settling a memory in place", async ({ page }) => {
  // Other journeys settle what the demo starts with, so this one brings its own.
  await fetch(`${DAEMON}/mock/projects/quark/memory/proposals`, { method: "POST", body: JSON.stringify({ text: "Run the parser tests with --release" }) });
  await open(page, "#/");
  await page.getByTestId("ll-inbox").click();
  await expect(page).toHaveURL(/#\/inbox$/);
  await expect(page.getByTestId("inbox-summary")).toContainText(/needs? you/);
  const needs = page.getByTestId("inbox-needs"), running = page.getByTestId("inbox-running");
  await expect(needs.getByTestId("inbox-card").first()).toBeVisible();
  await expect(needs.getByTestId("project-label").first()).toBeVisible();

  // A running worker shows what it did last without leaving the inbox.
  const worker = running.getByTestId("inbox-card").first();
  await worker.getByRole("button", { name: "Last steps" }).click();
  await expect(worker.getByTestId("worker-steps")).toBeVisible();
  await page.screenshot({ path: "test-results/inbox-board.png" });

  // List is remembered; a filter narrows to its lane.
  await page.getByTestId("inbox-layout-list").click();
  await expect(page.getByTestId("inbox-lanes")).toHaveAttribute("data-layout", "list");
  await page.reload();
  await expect(page.getByTestId("inbox-lanes")).toHaveAttribute("data-layout", "list");
  await page.screenshot({ path: "test-results/inbox-list.png" });
  await page.getByTestId("inbox-filter-memory").click();
  await expect(running).toHaveCount(0);
  const cards = needs.getByTestId("inbox-card");
  const before = await cards.count();
  expect(before).toBeGreaterThan(0);
  await cards.first().getByRole("button", { name: "Discard" }).click();
  await expect(cards).toHaveCount(before - 1);

  await page.getByTestId("open-decision-log").click();
  await expect(page).toHaveURL(/#\/decisions$/);
  await expect(page.getByTestId("decision-log-row").first()).toBeVisible();
});

test("recap: coming back after a gap says what happened, until it is marked as read", async ({ page }) => {
  await open(page, "#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  // Last here nine hours ago.
  await page.evaluate(() => {
    const key = Object.keys(localStorage).find((k) => k.endsWith(".lastHere"))!;
    localStorage.setItem(key, String(Date.now() - 9 * 3_600_000));
  });
  await page.reload();
  const recap = page.getByTestId("recap");
  await expect(recap.getByTestId("recap-summary")).toContainText(/\d+ events/);
  await expect(recap.getByTestId("recap-spark")).toBeVisible();
  await expect(recap.getByTestId("recap-card").first()).toBeVisible();
  await page.screenshot({ path: "test-results/recap.png" });
  await page.reload();
  await expect(recap).toBeVisible();
  await page.getByTestId("recap-mark-read").click();
  await expect(recap).toHaveCount(0);
  await page.reload();
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await expect(recap).toHaveCount(0);
});
