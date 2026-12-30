// The worker header (.worker-head) in the project panel beside the coordinator
// and in the expanded worker's center: two groups that wrap only between
// themselves from 360px of container width up, and inside themselves below it.
// Row 1 is the state dot, the title, the state pill and the pull request link;
// row 2 is the harness chip, Discuss and the controls. At 560px and below the
// state pill and harness chip step aside and the pull request link stays
// visible. No visible items cross, no item leaves its group (or .worker-center
// when expanded), and the title keeps at least 120px. The demo tasks are in
// review and done, both with a pull request, an OpenCode harness and a long
// model name.
import { expect, test, type Page } from "@playwright/test";

const DAEMON = "http://127.0.0.1:7392";

async function openWorker(page: Page, id: string, width: number, panelWidth?: number, theme?: "light" | "dark") {
  await page.setViewportSize({ width, height: width === 390 ? 844 : 900 });
  if (panelWidth !== undefined) {
    await page.addInitScript((w) => localStorage.setItem("quark.projectPanelWidth.worker", String(w)), panelWidth);
  }
  await page.goto(`/?daemon=${DAEMON}${theme ? `&theme=${theme}` : ""}#/t/${id}`);
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await expect(page.getByTestId("worker-pr-link")).toBeVisible();
  await page.waitForTimeout(400);
}

interface HeadInfo {
  crossings: string[];
  titleWidth: number;
  // Rows measured by the items' top edges, not by a pixel height.
  rows: string[][];
  visible: Record<string, boolean>;
  // Items that paint past their own group's box: how the pull request link
  // got over the harness chip when the main group shrank below its content.
  groupEscapes: string[];
  // Items that paint past .worker-center (expanded worker only).
  centerEscapes: string[];
}

async function headInfo(page: Page): Promise<HeadInfo> {
  return page.evaluate(() => {
    const head = document.querySelector(".worker-head") as HTMLElement | null;
    if (!head) return { crossings: ["no .worker-head"], titleWidth: 0, rows: [], visible: {}, groupEscapes: [], centerEscapes: [] };
    const items: { name: string; r: DOMRect }[] = [];
    const collect = (el: Element, name: string) => {
      const s = getComputedStyle(el);
      if (s.display === "none" || s.visibility === "hidden") return;
      const r = el.getBoundingClientRect();
      if (r.width > 1 && r.height > 1) items.push({ name, r });
    };
    // Leaf-level visible items: the .wh-main/.wh-side groups and the controls
    // wrapper are not items, their children are.
    for (const group of head.children) {
      for (const child of group.children) {
        if (child.classList.contains("controls")) {
          for (const btn of child.querySelectorAll("button")) collect(btn, `controls > ${btn.getAttribute("data-testid") ?? btn.textContent?.trim()}`);
        } else {
          collect(child, (child as HTMLElement).dataset?.testid ?? child.className ?? child.tagName);
        }
      }
    }
    const crossings: string[] = [];
    for (let i = 0; i < items.length; i++) for (let j = i + 1; j < items.length; j++) {
      const x = Math.min(items[i].r.right, items[j].r.right) - Math.max(items[i].r.left, items[j].r.left);
      const y = Math.min(items[i].r.bottom, items[j].r.bottom) - Math.max(items[i].r.top, items[j].r.top);
      if (x > 1 && y > 1) crossings.push(`${items[i].name} crosses ${items[j].name} by ${Math.round(x)}x${Math.round(y)}px`);
    }
    const hr = head.getBoundingClientRect();
    for (const { name, r } of items) {
      if (r.left < hr.left - 1 || r.right > hr.right + 1) crossings.push(`${name} paints past the header edge`);
    }
    // Rows by top edges: items centred in a row have tops within 20px of the
    // row's first (highest) item; the next row starts at least a row height on.
    const rows: { minTop: number; names: string[] }[] = [];
    for (const { name, r } of [...items].sort((a, b) => a.r.top - b.r.top)) {
      const target = rows.find((row) => r.top - row.minTop <= 20);
      if (target) target.names.push(name);
      else rows.push({ minTop: r.top, names: [name] });
    }
    const rowNames = rows.map((row) => row.names);
    const visible: Record<string, boolean> = {};
    for (const sel of ["task-state", "task-harness", "worker-pr-link", "discuss", "worker-expand"]) {
      const el = head.querySelector(`[data-testid="${sel}"]`);
      visible[sel] = !!el && getComputedStyle(el).display !== "none" && el.getBoundingClientRect().width > 1;
    }
    const groupEscapes: string[] = [];
    for (const group of head.children) {
      const gr = group.getBoundingClientRect();
      for (const child of group.children) {
        const leaves = child.classList.contains("controls") ? [...child.children] : [child];
        for (const leaf of leaves) {
          const r = leaf.getBoundingClientRect();
          if (r.width > 1 && r.height > 1 && (r.right > gr.right + 1 || r.left < gr.left - 1)) {
            groupEscapes.push(`${(leaf as HTMLElement).dataset?.testid ?? leaf.className} leaves ${group.className} by ${Math.round(Math.max(r.right - gr.right, gr.left - r.left))}px`);
          }
        }
      }
    }
    const centerEscapes: string[] = [];
    const center = document.querySelector(".worker-center") as HTMLElement | null;
    if (center) {
      const cr = center.getBoundingClientRect();
      for (const { name, r } of items) {
        if (r.left < cr.left - 1 || r.right > cr.right + 1) centerEscapes.push(`${name} leaves .worker-center`);
      }
    }
    const h1 = head.querySelector("h1") as HTMLElement | null;
    return { crossings, titleWidth: h1?.getBoundingClientRect().width ?? 0, rows: rowNames, visible, groupEscapes, centerEscapes };
  });
}

test.beforeAll(async () => {
  expect((await fetch(`${DAEMON}/mock/long-text`, { method: "POST" })).ok).toBe(true);
});

const CASES: { label: string; width: number; panel?: number; narrow: boolean }[] = [
  { label: "panel 580px", width: 1400, panel: 580, narrow: false },
  { label: "panel 565px", width: 1400, panel: 565, narrow: false },
  { label: "panel 700px", width: 1400, panel: 700, narrow: false },
  { label: "panel 360px", width: 1400, panel: 360, narrow: true },
  { label: "page at 390px", width: 390, narrow: true },
];

for (const [id, state] of [["lt-review-opencode", "In review"], ["lt-done-opencode", "Done"]] as const) {
  for (const c of CASES) {
    test(`worker head: ${c.label}, no crossings, at most two rows (${state})`, async ({ page }) => {
      await openWorker(page, id, c.width, c.panel);
      await expect(page.getByTestId("task-state").first()).toBeAttached();
      if (!c.narrow) await expect(page.getByTestId("task-state")).toHaveText(state);
      const info = await headInfo(page);
      if (c.panel === 580) await page.screenshot({ path: `test-results/worker-head-1400-panel-580-${state.replace(" ", "-").toLowerCase()}.png` });
      if (c.panel === 360) await page.screenshot({ path: `test-results/worker-head-1400-panel-360-${state.replace(" ", "-").toLowerCase()}.png` });
      if (c.width === 390) await page.screenshot({ path: `test-results/worker-head-390-${state.replace(" ", "-").toLowerCase()}.png` });
      expect(info.crossings, JSON.stringify(info)).toEqual([]);
      expect(info.titleWidth, JSON.stringify(info)).toBeGreaterThanOrEqual(120);
      expect(info.rows.length, JSON.stringify(info)).toBeLessThanOrEqual(2);
      expect(info.rows.length, JSON.stringify(info)).toBeGreaterThanOrEqual(1);
      // The pull request link is always visible.
      expect(info.visible["worker-pr-link"], JSON.stringify(info)).toBe(true);
      const first = info.rows[0];
      expect(first.some((n) => n.startsWith("ui-dot")), JSON.stringify(info)).toBe(true);
      expect(first.some((n) => n.includes("wh-text")), JSON.stringify(info)).toBe(true);
      if (c.narrow) {
        expect(info.visible["task-state"], JSON.stringify(info)).toBe(false);
        expect(info.visible["task-harness"], JSON.stringify(info)).toBe(false);
        expect(first.some((n) => n === "worker-pr-link"), JSON.stringify(info)).toBe(true);
        const second = info.rows[1] ?? [];
        expect(second.some((n) => n === "discuss"), JSON.stringify(info)).toBe(true);
        expect(second.some((n) => n === "worker-expand"), JSON.stringify(info)).toBe(true);
      } else {
        expect(info.visible["task-state"], JSON.stringify(info)).toBe(true);
        expect(info.visible["task-harness"], JSON.stringify(info)).toBe(true);
        expect(first.some((n) => n === "task-state"), JSON.stringify(info)).toBe(true);
        expect(first.some((n) => n === "worker-pr-link"), JSON.stringify(info)).toBe(true);
        const second = info.rows[1] ?? [];
        expect(second.some((n) => n === "task-harness"), JSON.stringify(info)).toBe(true);
        expect(second.some((n) => n === "discuss"), JSON.stringify(info)).toBe(true);
        expect(second.some((n) => n === "worker-expand"), JSON.stringify(info)).toBe(true);
      }
      if (c.panel === 360) {
        // Restoring container-type: inline-size on .worker-panel hides the
        // composer's hint at 420px and below.
        await expect(page.locator(".worker-panel .composer-hint")).toBeHidden();
      }
    });
  }
}

async function checkSweepWidth(page: Page, panel: number, wideFont: boolean) {
  await page.addInitScript((w) => localStorage.setItem("quark.projectPanelWidth.worker", String(w)), panel);
  await page.reload();
  await expect(page.getByTestId("worker-view")).toBeVisible();
  // Wait for the layout at this width, not for a fixed time.
  await expect.poll(() => page.evaluate(() => document.querySelector(".worker-head")?.getBoundingClientRect().width ?? 0), { timeout: 10_000 }).toBe(panel - 1);
  if (wideFont) await page.addStyleTag({ content: ".worker-head { letter-spacing: 0.06em; }" });
  const info = await headInfo(page);
  const at = `${wideFont ? "wide font, " : ""}panel ${panel}px`;
  expect(info.crossings, `${at}: ${JSON.stringify(info)}`).toEqual([]);
  expect(info.rows.length, `${at}: ${JSON.stringify(info)}`).toBeLessThanOrEqual(2);
  expect(info.titleWidth, `${at}: ${JSON.stringify(info)}`).toBeGreaterThanOrEqual(120);
  expect(info.visible["worker-pr-link"], `${at}: ${JSON.stringify(info)}`).toBe(true);
  if (panel <= 560) {
    expect(info.visible["task-state"], `${at}: ${JSON.stringify(info)}`).toBe(false);
    expect(info.visible["task-harness"], `${at}: ${JSON.stringify(info)}`).toBe(false);
  } else {
    expect(info.visible["task-state"], `${at}: ${JSON.stringify(info)}`).toBe(true);
    expect(info.visible["task-harness"], `${at}: ${JSON.stringify(info)}`).toBe(true);
  }
}

for (const wideFont of [false, true]) {
  test(`worker head sweep: panel widths 360 to 1000px in steps of 40px${wideFont ? ", wider font" : ""}`, async ({ page }) => {
    test.setTimeout(180_000);
    // Wide enough for a 1000px panel beside the 360px minimum coordinator.
    await page.setViewportSize({ width: 1700, height: 900 });
    await page.goto(`/?daemon=${DAEMON}#/t/lt-review-opencode`);
    await expect(page.getByTestId("worker-view")).toBeVisible();
    for (let panel = 360; panel <= 1000; panel += 40) await checkSweepWidth(page, panel, wideFont);
  });
}

// Every state label that can occur with a pull request (util.ts STATES), with
// the longest labels included. The page stays open: the state changes through
// the demo server, and the width through a reload, so nothing waits on a timer.
const STATES: [string, string][] = [
  ["queued", "Queued"], ["running", "Running"], ["needs_decision", "Needs decision"],
  ["blocked", "Blocked"], ["paused", "Paused"], ["in_review", "In review"],
  ["done", "Done"], ["failed", "Failed"], ["cancelled", "Cancelled"], ["unknown", "Unknown"],
];
const ACTIVE = new Set(["queued", "running", "needs_decision", "blocked", "paused", "in_review", "unknown"]);

for (const wideFont of [false, true]) {
  test(`worker head sweep: every state, panel widths 360 to 1000px in steps of 20px${wideFont ? ", wider font" : ""}`, async ({ page }) => {
    test.setTimeout(300_000);
    await page.setViewportSize({ width: 1700, height: 900 });
    await page.goto(`/?daemon=${DAEMON}#/t/lt-review-opencode`);
    await expect(page.getByTestId("worker-view")).toBeVisible();
    try {
      for (let panel = 360; panel <= 1000; panel += 20) {
        await page.addInitScript((w) => localStorage.setItem("quark.projectPanelWidth.worker", String(w)), panel);
        await page.reload();
        await expect(page.getByTestId("worker-view")).toBeVisible();
        await expect.poll(() => page.evaluate(() => document.querySelector(".worker-head")?.getBoundingClientRect().width ?? 0), { timeout: 10_000 }).toBe(panel - 1);
        if (wideFont) await page.addStyleTag({ content: ".worker-head { letter-spacing: 0.06em; }" });
        for (const [state, label] of STATES) {
          const r = await page.request.post(`${DAEMON}/mock/task-state`, { data: { id: "lt-review-opencode", state } });
          expect(r.ok()).toBe(true);
          // The event can land before the app subscribes after a reload; if the
          // pill does not follow, reload and let the fresh fetch decide.
          let settled = true;
          try {
            await expect.poll(() => page.evaluate(() => document.querySelector('[data-testid="task-state"]')?.textContent?.trim() ?? ""), { timeout: 5_000 }).toBe(label);
          } catch { settled = false; }
          if (!settled) {
            await page.reload();
            await expect(page.getByTestId("worker-view")).toBeVisible();
            await expect.poll(() => page.evaluate(() => document.querySelector('[data-testid="task-state"]')?.textContent?.trim() ?? ""), { timeout: 10_000 }).toBe(label);
          }
          const info = await headInfo(page);
          const at = `${wideFont ? "wide font, " : ""}panel ${panel}px, ${label}`;
          expect(info.crossings, `${at}: ${JSON.stringify(info)}`).toEqual([]);
          expect(info.groupEscapes, `${at}: ${JSON.stringify(info)}`).toEqual([]);
          expect(info.rows.length, `${at}: ${JSON.stringify(info)}`).toBeLessThanOrEqual(2);
          expect(info.titleWidth, `${at}: ${JSON.stringify(info)}`).toBeGreaterThanOrEqual(120);
          expect(info.visible["worker-pr-link"], `${at}: ${JSON.stringify(info)}`).toBe(true);
          if (panel <= 560) {
            expect(info.visible["task-state"], `${at}: ${JSON.stringify(info)}`).toBe(false);
            expect(info.visible["task-harness"], `${at}: ${JSON.stringify(info)}`).toBe(false);
          } else {
            expect(info.visible["task-state"], `${at}: ${JSON.stringify(info)}`).toBe(true);
            expect(info.visible["task-harness"], `${at}: ${JSON.stringify(info)}`).toBe(true);
          }
          // Discuss, Cancel/Relaunch or Clear/Relaunch, as they are in that state.
          const flat = info.rows.flat();
          expect(flat.some((n) => n === "discuss"), `${at}: ${JSON.stringify(info)}`).toBe(true);
          expect(flat.some((n) => n === "worker-expand"), `${at}: ${JSON.stringify(info)}`).toBe(true);
          if (ACTIVE.has(state)) {
            expect(flat.some((n) => n === "controls > cancel"), `${at}: ${JSON.stringify(info)}`).toBe(true);
          } else {
            expect(flat.some((n) => n === "controls > clear"), `${at}: ${JSON.stringify(info)}`).toBe(true);
          }
          expect(flat.some((n) => n === "controls > relaunch"), `${at}: ${JSON.stringify(info)}`).toBe(true);
        }
      }
    } finally {
      await page.request.post(`${DAEMON}/mock/task-state`, { data: { id: "lt-review-opencode", state: "in_review" } }).catch(() => undefined);
    }
  });
}

// The expanded worker: .worker-center is a query container too, so the same
// 560px rule applies. The pane gives way to the center (see .worker in
// styles.css), so the center is at least 360px where there is room for both
// columns and half the room otherwise. Sweep by window width, not by assumed
// center widths: the default pane and a remembered 1000px pane, all state
// labels, normal and wider font. From 360px of center on, two rows at most;
// below that, no limit, but nothing crosses or leaves its group or the center.
for (const wideFont of [false, true]) for (const remembered of [false, true]) {
  test(`worker head sweep: expanded by window width, ${remembered ? "remembered 1000px pane" : "default pane"}${wideFont ? ", wider font" : ""}`, async ({ page }) => {
    test.setTimeout(300_000);
    await page.setViewportSize({ width: 1700, height: 900 });
    await page.goto(`/?daemon=${DAEMON}#/t/lt-review-opencode`);
    await expect(page.getByTestId("worker-view")).toBeVisible();
    try {
      for (const width of [390, 600, 660, 730, 764, 800, 860, 960, 1100, 1280]) {
        await page.setViewportSize({ width, height: 900 });
        await page.evaluate((remember) => {
          if (remember) localStorage.setItem("quark.workPaneWidth", "1000");
          else localStorage.removeItem("quark.workPaneWidth");
        }, remembered);
        await page.reload();
        await expect(page.getByTestId("worker-view")).toBeVisible();
        if (!(await page.locator(".worker-center").count())) await page.getByTestId("worker-expand").click();
        const center = await expect.poll(() => page.evaluate(() => document.querySelector(".worker-center")?.getBoundingClientRect().width ?? 0), { timeout: 10_000 }).toBeGreaterThan(0).then(() => page.evaluate(() => document.querySelector(".worker-center")?.getBoundingClientRect().width ?? 0));
        if (wideFont) await page.addStyleTag({ content: ".worker-head { letter-spacing: 0.06em; }" });
        for (const [state, label] of STATES) {
          const r = await page.request.post(`${DAEMON}/mock/task-state`, { data: { id: "lt-review-opencode", state } });
          expect(r.ok()).toBe(true);
          let settled = true;
          try {
            await expect.poll(() => page.evaluate(() => document.querySelector('[data-testid="task-state"]')?.textContent?.trim() ?? ""), { timeout: 5_000 }).toBe(label);
          } catch { settled = false; }
          if (!settled) {
            await page.reload();
            await expect(page.getByTestId("worker-view")).toBeVisible();
            if (wideFont) await page.addStyleTag({ content: ".worker-head { letter-spacing: 0.06em; }" });
            await expect.poll(() => page.evaluate(() => document.querySelector('[data-testid="task-state"]')?.textContent?.trim() ?? ""), { timeout: 10_000 }).toBe(label);
          }
          const info = await headInfo(page);
          const at = `${wideFont ? "wide font, " : ""}${remembered ? "remembered pane, " : "default pane, "}window ${width}px (center ${center}px), ${label}`;
          expect(info.crossings, `${at}: ${JSON.stringify(info)}`).toEqual([]);
          expect(info.groupEscapes, `${at}: ${JSON.stringify(info)}`).toEqual([]);
          expect(info.centerEscapes, `${at}: ${JSON.stringify(info)}`).toEqual([]);
          if (center >= 360) expect(info.rows.length, `${at}: ${JSON.stringify(info)}`).toBeLessThanOrEqual(2);
          expect(info.titleWidth, `${at}: ${JSON.stringify(info)}`).toBeGreaterThanOrEqual(120);
          expect(info.visible["worker-pr-link"], `${at}: ${JSON.stringify(info)}`).toBe(true);
          if (center <= 560) {
            expect(info.visible["task-state"], `${at}: ${JSON.stringify(info)}`).toBe(false);
            expect(info.visible["task-harness"], `${at}: ${JSON.stringify(info)}`).toBe(false);
          } else {
            expect(info.visible["task-state"], `${at}: ${JSON.stringify(info)}`).toBe(true);
            expect(info.visible["task-harness"], `${at}: ${JSON.stringify(info)}`).toBe(true);
          }
          const flat = info.rows.flat();
          expect(flat.some((n) => n === "discuss"), `${at}: ${JSON.stringify(info)}`).toBe(true);
          expect(flat.some((n) => n === "worker-expand"), `${at}: ${JSON.stringify(info)}`).toBe(true);
          if (ACTIVE.has(state)) expect(flat.some((n) => n === "controls > cancel"), `${at}: ${JSON.stringify(info)}`).toBe(true);
          else expect(flat.some((n) => n === "controls > clear"), `${at}: ${JSON.stringify(info)}`).toBe(true);
          expect(flat.some((n) => n === "controls > relaunch"), `${at}: ${JSON.stringify(info)}`).toBe(true);
        }
      }
    } finally {
      await page.request.post(`${DAEMON}/mock/task-state`, { data: { id: "lt-review-opencode", state: "in_review" } }).catch(() => undefined);
    }
  });
}

test("worker head: a remembered 1000px pane keeps the center at least 360px and comes back", async ({ page }) => {
  await page.setViewportSize({ width: 1700, height: 900 });
  await page.goto(`/?daemon=${DAEMON}#/t/lt-review-opencode`);
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await page.evaluate(() => localStorage.setItem("quark.workPaneWidth", "1000"));
  await page.reload();
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await page.getByTestId("worker-expand").click();
  await expect.poll(() => page.evaluate(() => document.querySelector(".worker-pane")?.getBoundingClientRect().width ?? 0), { timeout: 10_000 }).toBe(1000);
  await page.setViewportSize({ width: 1100, height: 900 });
  await expect.poll(() => page.evaluate(() => document.querySelector(".worker-center")?.getBoundingClientRect().width ?? 0), { timeout: 10_000 }).toBeGreaterThanOrEqual(360);
  await page.setViewportSize({ width: 1700, height: 900 });
  await expect.poll(() => page.evaluate(() => document.querySelector(".worker-pane")?.getBoundingClientRect().width ?? 0), { timeout: 10_000 }).toBe(1000);
});

test("worker head: the work pane resizer still resizes and resets", async ({ page }) => {
  await page.setViewportSize({ width: 1700, height: 900 });
  await page.goto(`/?daemon=${DAEMON}#/t/lt-review-opencode`);
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await page.evaluate(() => localStorage.removeItem("quark.workPaneWidth"));
  await page.reload();
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await page.getByTestId("worker-expand").click();
  const paneWidth = () => page.evaluate(() => document.querySelector(".worker-pane")?.getBoundingClientRect().width ?? 0);
  await expect.poll(paneWidth, { timeout: 10_000 }).toBe(440);
  const resizer = page.getByTestId("pane-resizer");
  await resizer.focus();
  await resizer.press("ArrowLeft");
  await expect.poll(paneWidth, { timeout: 10_000 }).toBe(480);
  await resizer.press("ArrowRight");
  await expect.poll(paneWidth, { timeout: 10_000 }).toBe(440);
  // Double-click resets from a non-default width, so the reset is observable.
  await resizer.press("ArrowLeft");
  await expect.poll(paneWidth, { timeout: 10_000 }).toBe(480);
  await resizer.dblclick();
  await expect.poll(paneWidth, { timeout: 10_000 }).toBe(440);
});


test("worker head: widest panel at 1400px takes one row", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 900 });
  // The widest panel beside the coordinator: 1400 - 280 left list - 360 minimum coordinator.
  await page.addInitScript(() => localStorage.setItem("quark.projectPanelWidth.worker", "760"));
  await page.goto(`/?daemon=${DAEMON}#/t/lt-review-opencode`);
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await expect.poll(() => headInfo(page).then((info) => info.rows.length), { timeout: 10_000 }).toBe(1);
  const info = await headInfo(page);
  expect(info.crossings, JSON.stringify(info)).toEqual([]);
  expect(info.titleWidth, JSON.stringify(info)).toBeGreaterThanOrEqual(120);
});

async function modelInfo(page: Page) {
  return page.evaluate(() => {
    const el = document.querySelector('[data-testid="task-model"]') as HTMLElement | null;
    if (!el) return { width: 0, text: "", full: false };
    return { width: el.getBoundingClientRect().width, text: el.textContent ?? "", full: el.scrollWidth <= el.clientWidth + 1 };
  });
}

for (const [panel, width] of [[580, 1400], [1000, 1700]] as const) {
  test(`worker head: the model takes room at panel ${panel}px`, async ({ page }) => {
    await openWorker(page, "lt-review-opencode", width, panel);
    const info = await modelInfo(page);
    expect(info.width, JSON.stringify(info)).toBeGreaterThanOrEqual(60);
    expect(info.text.trim().startsWith("· genesis"), JSON.stringify(info)).toBe(true);
  });
}

test("worker head: a short model name is shown in full where there is room", async ({ page }) => {
  await openWorker(page, "lt-review-opencode-short", 1700, 1000);
  const info = await modelInfo(page);
  expect(info.width, JSON.stringify(info)).toBeGreaterThanOrEqual(60);
  expect(info.text.trim()).toBe("· genesis/glimmer");
  expect(info.full, JSON.stringify(info)).toBe(true);
});

test("worker head: a cleared worker, in the panel at 360px and expanded at 800px", async ({ page }) => {
  // Clear the done task first: ClearedWorker renders WorkerHead with only the
  // expand button (no controls), in both the panel and the expanded center.
  const clear = await page.request.post(`${DAEMON}/v1/tasks/lt-done-opencode:clear`, { data: {} });
  expect(clear.ok()).toBe(true);
  await page.setViewportSize({ width: 1400, height: 900 });
  await page.addInitScript(() => localStorage.setItem("quark.projectPanelWidth.worker", "360"));
  await page.goto(`/?daemon=${DAEMON}#/t/lt-done-opencode`);
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await expect(page.getByTestId("worker-cleared")).toBeVisible();
  const panelInfo = await headInfo(page);
  expect(panelInfo.crossings, JSON.stringify(panelInfo)).toEqual([]);
  expect(panelInfo.groupEscapes, JSON.stringify(panelInfo)).toEqual([]);
  expect(panelInfo.titleWidth, JSON.stringify(panelInfo)).toBeGreaterThanOrEqual(120);
  expect(panelInfo.visible["worker-pr-link"], JSON.stringify(panelInfo)).toBe(true);
  expect(panelInfo.rows.length, JSON.stringify(panelInfo)).toBeLessThanOrEqual(2);
  await page.setViewportSize({ width: 800, height: 900 });
  await page.getByTestId("worker-expand").click();
  await expect.poll(() => page.evaluate(() => document.querySelector(".worker-center")?.getBoundingClientRect().width ?? 0), { timeout: 10_000 }).toBeGreaterThanOrEqual(360);
  const centerInfo = await headInfo(page);
  expect(centerInfo.crossings, JSON.stringify(centerInfo)).toEqual([]);
  expect(centerInfo.groupEscapes, JSON.stringify(centerInfo)).toEqual([]);
  expect(centerInfo.centerEscapes, JSON.stringify(centerInfo)).toEqual([]);
  expect(centerInfo.titleWidth, JSON.stringify(centerInfo)).toBeGreaterThanOrEqual(120);
  expect(centerInfo.visible["worker-pr-link"], JSON.stringify(centerInfo)).toBe(true);
});

for (const theme of ["light", "dark"] as const) {
  test(`worker head at 1400px, panel 580px: ${theme}, no crossings, at most two rows`, async ({ page }) => {
    await openWorker(page, "lt-review-opencode", 1400, 580, theme);
    const info = await headInfo(page);
    await page.screenshot({ path: `test-results/worker-head-1400-panel-580-${theme}.png` });
    expect(info.crossings, JSON.stringify(info)).toEqual([]);
    expect(info.rows.length, JSON.stringify(info)).toBeLessThanOrEqual(2);
    expect(info.titleWidth, JSON.stringify(info)).toBeGreaterThanOrEqual(120);
  });
}
