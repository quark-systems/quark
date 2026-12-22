// Long text never runs out of its box (docs/design-system/README.md, "Long text"). The demo daemon
// seeds a Project whose names, titles, questions, options, paths and URLs are all long, and every
// screen that shows them is checked for text spilling over an edge or cut mid-letter.
import { expect, test, type Page } from "@playwright/test";
import { findOverflows } from "./overflow";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);

test.beforeAll(async () => {
  const r = await fetch(`${DAEMON}/mock/long-text`, { method: "POST" });
  expect(r.ok).toBe(true);
});

const SCREENS: [string, string, string][] = [
  ["all projects", "#/", "[data-testid=project-card], main"],
  ["agents tab with an inline decision", "#/p/longtext", "[data-testid=decision-card]"],
  ["side chat with cited sources", "#/p/longtext/s/sc-long", "[data-testid=answer-sources]"],
  ["work board", "#/p/longtext/work", "main"],
  ["decisions log", "#/p/longtext/decisions/d-long", "[data-testid=decision-detail]"],
  ["decisions inbox", "#/inbox/d-long", "[data-testid=decision-detail]"],
  ["pull requests", "#/p/longtext/prs", "main"],
  ["one pull request", "#/pr/pr-long", "main"],
  ["issues", "#/p/longtext/issues/lt-1", "main"],
  ["memory", "#/p/longtext/memory", "main"],
  ["library", "#/p/longtext/library", "main"],
  ["overview", "#/p/longtext/overview", "main"],
  ["settings", "#/p/longtext/settings", "main"],
  ["dispatch rules", "#/p/longtext/settings/dispatch", "[data-testid=dispatch-candidate]"],
  ["split plan", "#/p/longtext/split", "[data-testid=split-items]"],
  ["hand-over plan", "#/p/longtext/transfer", "[data-testid=transfer-items]"],
  ["PR center", "#/prs", "main"],
  ["privacy", "#/privacy", "[data-testid=privacy]"],
  ["about", "#/about", "[data-testid=about]"],
  ["connections", "#/connections", "[data-testid=connections]"],
  ["all projects library", "#/library", "main"],
];

// The default window and a narrow one, where panes and header bars are tightest.
for (const width of [1400, 1024]) for (const [name, hash, ready] of SCREENS) {
  test(`long text stays inside its box at ${width}px: ${name}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await open(page, hash);
    await expect(page.locator(ready).first()).toBeVisible();
    await page.waitForTimeout(300);
    const found = await findOverflows(page);
    await page.screenshot({ path: `test-results/long-text-${width}-${name.replace(/\W+/g, "-")}.png` });
    expect(found, JSON.stringify(found, null, 1)).toEqual([]);
  });
}

test("long text stays inside its box: merge plan", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  await page.route(`${DAEMON}/v1/projects/longtext/transfer`, async (r) => {
    const answer = await r.fetch();
    await r.fulfill({ response: answer, json: { ...await answer.json(), spec: { to: "longtext", merge: true } } });
  });
  await open(page, "#/p/longtext/transfer");
  await expect(page.getByTestId("merge-totals")).toBeVisible();
  await page.waitForTimeout(300);
  const found = await findOverflows(page);
  await page.screenshot({ path: "test-results/long-text-merge.png" });
  expect(found, JSON.stringify(found, null, 1)).toEqual([]);
});

test("long text stays inside its box: worker view", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  const tasks = await (await fetch(`${DAEMON}/v1/projects/longtext/tasks`)).json() as { id: string; state: string }[];
  const running = tasks.find((t) => t.state === "running")!;
  await open(page, `#/t/${running.id}`);
  await page.waitForTimeout(800);
  const found = await findOverflows(page);
  await page.screenshot({ path: "test-results/long-text-worker.png" });
  expect(found, JSON.stringify(found, null, 1)).toEqual([]);
});

test("long text stays inside its box: dispatch candidate editor", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  await open(page, "#/p/longtext/settings/dispatch");
  // Claude Code has six effort levels, the most any harness has; each keeps its whole word.
  await page.getByTestId("dispatch-candidate").first().click();
  const editor = page.getByTestId("dispatch-candidate-editor");
  await expect(editor.getByTestId("candidate-1-effort-medium")).toBeVisible();
  for (const seg of await editor.getByTestId("candidate-1-effort").getByRole("radio").all()) {
    expect(await seg.evaluate((el) => [el, ...el.querySelectorAll("span")].every((x) => x.scrollWidth <= x.clientWidth)), await seg.getAttribute("aria-label") ?? "").toBe(true);
  }
  await page.waitForTimeout(300);
  const found = await findOverflows(page);
  await page.screenshot({ path: "test-results/long-text-candidate-editor.png" });
  expect(found, JSON.stringify(found, null, 1)).toEqual([]);
});
