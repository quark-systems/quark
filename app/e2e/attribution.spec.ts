// Who is accountable and what started the work: a task view and Project settings
// with mocked started_by / accountable snapshots, including the quiet case.
import { expect, test, type Page } from "@playwright/test";
import { findOverflows } from "./overflow";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);

test.beforeAll(async () => {
  const r = await fetch(`${DAEMON}/mock/attribution`, { method: "POST" });
  expect(r.ok).toBe(true);
  const e = await fetch(`${DAEMON}/mock/attribution-event-first`, { method: "POST" });
  expect(e.ok).toBe(true);
});

test("task view: a signed-in person who asked, and the owner as fallback", async ({ page }) => {
  await open(page, "#/t/attr-signed-in-asker");
  const a = page.getByTestId("attribution");
  await expect(a).toBeVisible();
  await expect(a).toContainText("Accountable");
  await expect(a).toContainText("Ada Lovelace");
  // The same person asked and started it: said once, proof straight after the name.
  await expect(a).toContainText("Accountable: Ada Lovelace · confirmed by sign-in · asked for this task");
  await expect(a).toHaveCount(1);
  // Hover says more than the line, even when nothing is cut.
  await a.hover();
  await expect(a).toHaveAttribute("title", /asked for this task and started it · confirmed by sign-in/);
  await page.screenshot({ path: "test-results/attribution-signed-in.png" });

  await open(page, "#/t/attr-owner-fallback");
  await expect(page.getByTestId("attribution")).toContainText("Grace Hopper");
  await expect(page.getByTestId("attribution")).toContainText("confirmed by sign-in · Started by: the coordinator");
  await expect(page.getByTestId("attribution")).not.toContainText("the Project's owner when this task started");
  await page.getByTestId("attribution").hover();
  await expect(page.getByTestId("attribution")).toHaveAttribute("title", /the Project's owner when this task started/);
  await page.screenshot({ path: "test-results/attribution-owner.png" });
});

test("task view: coordinator- and rule-started work, and a tracker", async ({ page }) => {
  await open(page, "#/t/attr-coordinator-started");
  await expect(page.getByTestId("attribution")).toContainText("the coordinator");
  await page.screenshot({ path: "test-results/attribution-coordinator.png" });
  await open(page, "#/t/attr-rule-started");
  await expect(page.getByTestId("attribution")).toContainText("an automatic rule");
  await expect(page.getByTestId("attribution")).not.toContainText("rule-42");
  await page.screenshot({ path: "test-results/attribution-rule.png" });
  // Tracker-started work with nothing known accountable stays quiet.
  await open(page, "#/t/attr-tracker-started");
  await expect(page.getByTestId("attribution")).toHaveCount(0);
});

test("task view: declared and not-known work stays quiet", async ({ page }) => {
  await open(page, "#/t/attr-declared-person");
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await expect(page.getByTestId("attribution")).toHaveCount(0);
  await open(page, "#/t/attr-not-known");
  await expect(page.getByTestId("attribution")).toHaveCount(0);
  // Started by the coordinator, accountable declared: still quiet.
  await open(page, "#/t/attr-coordinator-declared");
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await expect(page.getByTestId("attribution")).toHaveCount(0);
});

test("task view: a very long person name stays inside its box", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  await open(page, "#/t/attr-long-name");
  const a = page.getByTestId("attribution");
  await expect(a).toBeVisible();
  // The name cuts first: the proof itself is never cut, even if what follows it is.
  const cut = await a.evaluate((el) => {
    const spans = [...el.querySelectorAll("span")];
    const name = spans.find((s) => s.textContent!.startsWith("An extraordinarily"))!;
    const detail = spans.find((s) => s.textContent!.startsWith("confirmed by sign-in"))!;
    const node = detail.firstChild as Text;
    const range = document.createRange();
    range.setStart(node, 0);
    range.setEnd(node, "confirmed by sign-in".length);
    return { nameCut: name.scrollWidth > name.clientWidth + 1, proofVisible: range.getBoundingClientRect().right <= detail.getBoundingClientRect().right + 1 };
  });
  expect(cut).toEqual({ nameCut: true, proofVisible: true });
  await page.waitForTimeout(300);
  expect(await findOverflows(page)).toEqual([]);
  await page.screenshot({ path: "test-results/attribution-long-name.png" });
});

test("task view: a confirmed person with no name reads well, proof once", async ({ page }) => {
  await open(page, "#/t/attr-no-name");
  const a = page.getByTestId("attribution");
  await expect(a).toContainText("Accountable: a person confirmed by sign-in, name not known · Started by: the coordinator");
  await page.screenshot({ path: "test-results/attribution-no-name.png" });
});

test("task view: a long name cuts, but an unknown proof stays visible", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  await open(page, "#/t/attr-long-name-unknown-proof");
  const a = page.getByTestId("attribution");
  await expect(a).toBeVisible();
  await expect(a).toContainText("not known how the person was confirmed");
  // If the proof is cut, the name is already at its minimum width.
  const sizes = await a.evaluate((el) => {
    const spans = [...el.querySelectorAll("span")];
    const name = spans.find((s) => s.textContent!.startsWith("An extraordinarily"))!;
    const detail = spans.find((s) => s.textContent!.startsWith("not known how"))!;
    return { nameWidth: name.clientWidth, detailCut: detail.scrollWidth > detail.clientWidth + 1 };
  });
  if (sizes.detailCut) expect(sizes.nameWidth).toBeLessThanOrEqual(49);
  // One line only, even when the name and the proof both cut.
  expect((await a.boundingBox())!.height).toBeLessThanOrEqual(22);
  await page.waitForTimeout(300);
  expect(await findOverflows(page)).toEqual([]);
});

test("task view: a short name takes only its width, no gap before the proof", async ({ page }) => {
  await open(page, "#/t/attr-coordinator-started");
  const gap = await page.getByTestId("attribution").evaluate((el) => {
    const spans = [...el.querySelectorAll("span")];
    const name = spans.find((s) => s.textContent === "Grace Hopper")!;
    const after = spans[spans.indexOf(name) + 2]!;
    return after.getBoundingClientRect().left - name.getBoundingClientRect().right;
  });
  expect(gap).toBeLessThanOrEqual(20);
});

test("dark: the same lines on the task view and in settings", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  await open(page, "#/t/attr-signed-in-asker");
  await expect(page.getByTestId("attribution")).toBeVisible();
  await page.screenshot({ path: "test-results/attribution-signed-in-dark.png" });
  await open(page, "#/p/attribution/settings");
  await page.getByTestId("setting-started").scrollIntoViewIfNeeded();
  await expect(page.getByTestId("setting-started")).toBeVisible();
  await page.screenshot({ path: "test-results/attribution-settings-dark.png" });
});

test("Project settings: who started it and who was accountable at creation", async ({ page }) => {
  await open(page, "#/p/attribution/settings");
  const row = page.getByTestId("setting-started");
  await expect(row).toBeVisible();
  await expect(row).toContainText("Accountable when created");
  await expect(row).toContainText("Ada Lovelace");
  await expect(row).toContainText("asked for this Project and started it · confirmed by sign-in");
  await row.scrollIntoViewIfNeeded();
  await page.screenshot({ path: "test-results/attribution-settings.png" });
});

test("Project settings: declared and not-known Projects", async ({ page }) => {
  await open(page, "#/p/attribution-declared/settings");
  const declaredRow = page.getByTestId("setting-started");
  await expect(declaredRow).toContainText("This computer");
  await expect(declaredRow).toContainText("not confirmed by a sign-in");
  await expect(declaredRow.getByText("This computer")).toHaveCount(1);
  await declaredRow.scrollIntoViewIfNeeded();
  await page.screenshot({ path: "test-results/attribution-settings-declared.png" });
  await open(page, "#/p/attribution-notknown/settings");
  const row = page.getByTestId("setting-started");
  await expect(row.getByTestId("attribution")).toHaveText(/Not known/);
  await row.scrollIntoViewIfNeeded();
  await page.screenshot({ path: "test-results/attribution-settings-notknown.png" });
});

test("Project settings: a known starter with no accountable says Accountable: Not known too", async ({ page }) => {
  await open(page, "#/p/attribution-started-only/settings");
  const row = page.getByTestId("setting-started");
  await expect(row).toContainText("Accountable");
  await expect(row).toContainText("Not known");
  await expect(row).toContainText("the coordinator");
  await row.scrollIntoViewIfNeeded();
  await page.screenshot({ path: "test-results/attribution-settings-started-only.png" });
});

test("event first: opened after an event without attribution, asks once and shows the person", async ({ page }) => {
  await open(page, "#/t/attr-event-first");
  await expect(page.getByTestId("attribution")).toContainText("Ada Lovelace");
  await expect(page.getByTestId("attribution")).toContainText("confirmed by sign-in");
  await open(page, "#/p/attribution-event/settings");
  await expect(page.getByTestId("setting-started")).toContainText("Ada Lovelace");
  await expect(page.getByTestId("setting-started")).toContainText("the coordinator");
});

test("an old task asks once and says nothing, not Not known", async ({ page }) => {
  const asks: string[] = [];
  page.on("request", (r) => { if (new URL(r.url()).pathname === "/v1/tasks/attr-not-known") asks.push(r.url()); });
  await open(page, "#/t/attr-not-known");
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await expect(page.getByTestId("attribution")).toHaveCount(0);
  // The attribution ask (once per opening) may already have happened; nothing more asks.
  const before = asks.length;
  await page.waitForTimeout(500);
  expect(asks.length).toBe(before);
  expect(asks.length).toBeLessThanOrEqual(2); // the route's load plus at most one attribution ask
});

test("an old Project asks once and says Not known", async ({ page }) => {
  const asks: string[] = [];
  page.on("request", (r) => { if (new URL(r.url()).pathname === "/v1/projects/quark") asks.push(r.url()); });
  await open(page, "#/p/quark/settings");
  await expect(page.getByTestId("setting-started").getByTestId("attribution")).toHaveText(/Not known/);
  await page.waitForTimeout(500);
  expect(asks).toHaveLength(1);
});

test("Project settings: a Project with nothing recorded says one 'Not known' line", async ({ page }) => {
  await open(page, "#/p/quark/settings");
  const row = page.getByTestId("setting-started");
  await expect(row).toBeVisible();
  await expect(row.getByTestId("attribution")).toHaveText(/Not known/);
  await expect(row.getByTestId("attribution").locator("div")).toHaveCount(0);
});
