import { expect, test } from "@playwright/test";
import { findOverflows } from "./overflow";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: import("@playwright/test").Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);

test.beforeAll(async () => {
  const r = await fetch(`${DAEMON}/mock/attribution`, { method: "POST" });
  expect(r.ok).toBe(true);
});

async function whyProcessOnly(page: import("@playwright/test").Page, id: string) {
  await open(page, `#/t/${id}`);
  await page.getByRole("tab", { name: "Why this agent" }).click();
  return page.getByTestId("why-process-only");
}

test("process only: wrapped says it started with its own process list", async ({ page }) => {
  const line = await whyProcessOnly(page, "po-wrapped");
  await expect(line).toHaveText("Started with its own process list.");
  await expect(line).toHaveAttribute("data-person-text", "1");
});

test("process only: fallback says a worker works the same without one, with the reason, kept out of analytics", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const line = await whyProcessOnly(page, "po-fallback");
  await expect(line).toContainText("Started without its own process list. A worker works the same without one.");
  await expect(line).not.toContainText("running");
  await expect(line).toContainText("bwrap refused a new PID namespace");
  // The reason is daemon text: marked so a click sends no element text.
  await expect(line).toHaveAttribute("data-person-text", "1");
  expect(await findOverflows(page)).toEqual([]);
});

test("process only: a worker that has ended keeps its line", async ({ page }) => {
  const line = await whyProcessOnly(page, "po-ended-wrapped");
  await expect(line).toHaveText("Started with its own process list.");
});

test("process only: an ended fallback says the same sentence", async ({ page }) => {
  const line = await whyProcessOnly(page, "po-ended-fallback");
  await expect(line).toContainText("Started without its own process list. A worker works the same without one.");
  await expect(line).not.toContainText("running");
  await expect(line).toContainText("bwrap refused a new PID namespace");
});

for (const id of ["po-off", "po-unknown", "po-no-field"]) {
  test(`process only: ${id} shows nothing`, async ({ page }) => {
    const line = await whyProcessOnly(page, id);
    await expect(line).toHaveCount(0);
    await expect(page.getByTestId("why-this-agent")).not.toContainText("own process list");
  });
}
