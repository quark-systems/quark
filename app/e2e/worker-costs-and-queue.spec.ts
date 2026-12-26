// Steering with its trail, what a worker cost, and the dispatch queue with its two holds.
import { expect, test, type Page } from "@playwright/test";
import { findOverflows } from "./overflow";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);
const post = (path: string, body?: unknown, method = "POST") => fetch(DAEMON + path, { method, body: body ? JSON.stringify(body) : undefined });

/** A running worker of the demo project, whatever earlier journeys did to the others. */
async function runningTask(): Promise<string> {
  const tasks = await (await fetch(`${DAEMON}/v1/projects/quark/tasks`)).json();
  return tasks.find((t: { state: string; cleared_at?: string; parked_at?: string }) => t.state === "running" && !t.cleared_at && !t.parked_at).id;
}

test("steering: a message says how far it got, ⌘/Ctrl+Enter stops the worker to read it now, and a waiting one can be taken back", async ({ page }) => {
  const id = await runningTask();
  await open(page, `#/t/${encodeURIComponent(id)}`);
  const box = page.getByTestId("worker-composer");
  const text = box.getByRole("textbox", { name: "Message the worker" });
  await text.fill("Keep the old parser behind a flag");
  await text.press("Enter");
  await expect(box.getByTestId("steer-status")).toContainText("Answered", { timeout: 10_000 });
  await expect(box.getByTestId("steer-trail")).toContainText("Keep the old parser behind a flag");

  const asked = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith("/messages"));
  await text.fill("Stop, main is red");
  await text.press("Control+Enter");
  expect((await asked).postDataJSON()).toEqual({ text: "Stop, main is red", interrupt: true });
  await box.getByRole("button", { name: /All \d+ messages/ }).click();
  await expect(box.getByTestId("steer-messages").getByText("Answered").first()).toBeVisible();
  await page.screenshot({ path: "test-results/steering.png" });
  await box.getByRole("button", { name: "Hide" }).click();

  // While a prompt is on its screen a message waits, and can still be taken back.
  await post(`/mock/tasks/${encodeURIComponent(id)}/screen-prompt`);
  await expect(box.getByTestId("screen-prompt")).toBeVisible();
  await text.fill("Also bump the version");
  await text.press("Enter");
  const queued = box.getByTestId("steer-queued");
  await expect(queued).toContainText("Goes in once the prompt below is answered");
  await page.screenshot({ path: "test-results/steering-queued.png" });
  await queued.getByRole("button", { name: "Cancel" }).click();
  await expect(queued).toHaveCount(0);
  await box.getByTestId("screen-prompt").getByRole("button", { name: "Yes", exact: true }).click();
  await expect(box.getByTestId("screen-prompt")).toHaveCount(0);
});

test("cost: a worker's turns as a waterfall, in dollars or tokens, and the project's costliest workers", async ({ page }) => {
  const id = await runningTask();
  await open(page, `#/t/${encodeURIComponent(id)}`);
  await page.getByRole("tab", { name: "Cost" }).click();
  const panel = page.getByTestId("cost-panel");
  const steps = panel.getByTestId("cost-step");
  await expect(steps).toHaveCount(3);
  await expect(steps.first()).toContainText("The brief");
  await expect(panel.getByTestId("cost-total")).toHaveText(/^\$\d+\.\d\d$/);
  await expect(panel.getByTestId("cost-models")).toContainText("claude-sonnet-5-5");
  await page.screenshot({ path: "test-results/cost.png" });
  await panel.getByTestId("cost-unit-tokens").click();
  await expect(panel.getByTestId("cost-total")).toHaveText(/M$/);

  await open(page, "#/p/quark/metrics");
  const chart = page.getByTestId("metrics-spend-workers-chart");
  await chart.scrollIntoViewIfNeeded();
  await expect(chart.getByRole("link").first()).toBeVisible();
  await page.screenshot({ path: "test-results/cost-metrics.png" });
  await chart.getByRole("link").first().click();
  await expect(page.getByTestId("worker-view")).toBeVisible();
});

test("dispatch queue: what waits and why, who runs where, pausing, and a project's limit", async ({ page }) => {
  await open(page, "#/dispatch");
  await page.getByTestId("dispatch-tab-queue").click();
  const queue = page.getByTestId("dispatch-queue");
  await expect(queue.getByTestId("queue-card").first()).toBeVisible();
  await expect(queue.getByTestId("queue-track").first()).toBeVisible();
  await expect(queue.getByTestId("queue-backlog")).toBeVisible();
  await page.screenshot({ path: "test-results/queue.png", fullPage: true });

  await queue.getByTestId("queue-pause").click();
  await expect(queue.getByTestId("queue-paused")).toContainText("Dispatch is paused for every project");
  // A project's own Queue tab says so too, and sends you here to resume.
  const limit = queue.locator("[data-testid=queue-limit][data-project=quark]");
  await limit.getByTestId("queue-limit-select").click();
  await page.getByRole("option", { name: "3", exact: true }).click();
  await expect(limit).toContainText("3");
  await open(page, "#/p/quark/settings/dispatch");
  await page.getByTestId("dispatch-tab-queue").click();
  await expect(queue.getByTestId("queue-paused")).toContainText("every project");
  await expect(queue.getByTestId("queue-limit")).toHaveCount(1);
  await expect(queue.getByTestId("queue-limit")).toContainText("3");

  await open(page, "#/dispatch");
  await page.getByTestId("dispatch-tab-queue").click();
  await queue.getByTestId("queue-pause").click();
  await expect(queue.getByTestId("queue-paused")).toHaveCount(0);
  await post("/v1/projects/quark/dispatch/queue", { paused: false, max_workers: null }, "PUT");
});

for (const width of [1400, 1024]) {
  test(`long text stays inside its box at ${width}px: the queue, a worker's cost and its messages`, async ({ page }) => {
    await post("/mock/long-text");
    await page.setViewportSize({ width, height: 900 });
    await open(page, "#/dispatch");
    await page.getByTestId("dispatch-tab-queue").click();
    await expect(page.getByTestId("queue-card").first()).toBeVisible();
    expect(await findOverflows(page)).toEqual([]);

    const tasks = await (await fetch(`${DAEMON}/v1/projects/longtext/tasks`)).json();
    const id = tasks.find((t: { state: string }) => t.state === "running").id;
    await post(`/v1/tasks/${encodeURIComponent(id)}/messages`, { text: tasks[0].title.repeat(3) });
    await open(page, `#/t/${encodeURIComponent(id)}`);
    await page.getByRole("tab", { name: "Cost" }).click();
    await expect(page.getByTestId("cost-step").first()).toBeVisible();
    await expect(page.getByTestId("steer-status")).toBeVisible();
    expect(await findOverflows(page)).toEqual([]);
  });
}
