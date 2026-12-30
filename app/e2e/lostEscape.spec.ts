// Escape in the instant a menu, select or popover inside a dialog or drawer
// leaves the page: Radix puts the layer's own Escape listener back in an
// effect, so that press reaches no layer unless the layer's own
// useLostEscape takes it. Each lost-instant test installs a MutationObserver
// that dispatches the press the moment the inner layer leaves the page.
import { expect, test, type Page } from "@playwright/test";
import { fake } from "./deletingFake";

// SLOW_CPU=6 slows the page's main thread 6x (CDP), for the slowed runs.
test.beforeEach(async ({ page }) => {
  const rate = Number(process.env.SLOW_CPU);
  if (rate > 0) await (await page.context().newCDPSession(page)).send("Emulation.setCPUThrottlingRate", { rate });
});

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);

/** Dispatch Escape to the focused element the moment `selector` leaves the page. */
async function pressInTheInstant(page: Page, selector: string) {
  await page.evaluate((sel) => {
    const observer = new MutationObserver(() => {
      if (!document.querySelector(sel)) {
        observer.disconnect();
        document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
      }
    });
    observer.observe(document.body, { childList: true, subtree: true });
  }, selector);
}

/** Wait until a Radix layer is registered as the highest one (pointer-events flip). */
async function waitArmed(page: Page, testid: string) {
  await expect.poll(() => page.evaluate((id) => {
    const el = document.querySelector(`[data-testid="${id}"]`);
    return el ? getComputedStyle(el).pointerEvents : "";
  }, testid)).toBe("auto");
}

// --- Dialog with a Select: the hand-over dialog on a project's Settings page.

const AT = "2026-12-01T00:00:00Z";
const project = (id: string, name: string) => ({ id, name, goal: "", parent_id: null, status: "ready", repos: [], created_at: AT, updated_at: AT, archived_at: null });

async function handOver(page: Page) {
  const all = [project("prj_t", "Tempo"), project("prj_h", "Lakehouse")];
  await page.route((u) => u.origin === DAEMON && u.pathname.startsWith("/v1/projects"), async (r) => {
    const url = new URL(r.request().url());
    if (url.pathname === "/v1/projects") return r.fulfill({ json: all, headers: { "access-control-allow-origin": "*" } });
    const m = url.pathname.match(/^\/v1\/projects\/(prj_[a-z])$/);
    if (m) return r.fulfill({ json: all.find((p) => p.id === m[1]), headers: { "access-control-allow-origin": "*" } });
    if (url.pathname.endsWith("/transfer")) return r.fulfill({ status: 404, json: { error: { code: "not_found", message: "no plan" } }, headers: { "access-control-allow-origin": "*" } });
    return r.continue();
  });
  await page.setViewportSize({ width: 1440, height: 1000 });
  await open(page, "#/p/prj_t/settings/lifecycle");
  await page.getByTestId("plan-transfer").click();
  await expect(page.getByTestId("plan-transfer-dialog")).toBeVisible();
}

/** Two frames: the Select's layer registers as the highest one in an effect,
 *  which flushes before paint, so an Escape after this belongs to the Select.
 *  An Escape in the instant the Select OPENS, before that registration, closes
 *  the whole dialog instead: a known, separate fault, not repaired here. */
async function frames(page: Page) {
  await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r()))));
}

test("dialog: Escape with a Select open in it closes only the Select", async ({ page }) => {
  await handOver(page);
  await page.getByRole("combobox", { name: "Hand it to" }).click();
  await expect(page.getByRole("option", { name: "Lakehouse" })).toBeVisible();
  await frames(page);
  await page.keyboard.press("Escape");
  await expect(page.getByRole("option", { name: "Lakehouse" })).toHaveCount(0);
  await expect(page.getByTestId("plan-transfer-dialog")).toBeVisible();
});

test("dialog: an Escape in the instant its Select closes still closes the dialog", async ({ page }) => {
  await handOver(page);
  await page.getByRole("combobox", { name: "Hand it to" }).click();
  await expect(page.getByRole("option", { name: "Lakehouse" })).toBeVisible();
  await frames(page);
  // The listbox wrapper lingers after close; its open state is what leaves.
  await pressInTheInstant(page, '[role="listbox"][data-state="open"]');
  await page.keyboard.press("Escape");
  await expect(page.getByRole("option", { name: "Lakehouse" })).toHaveCount(0);
  await expect(page.getByTestId("plan-transfer-dialog")).toHaveCount(0);
});

// --- Quick ask: the side chat's "How to send it" list of choices.

async function quickAskBrief(page: Page) {
  await open(page, "#/p/quark/prs");
  await page.getByTestId("pr-row").filter({ hasText: "Terminal sessions over tmux control mode" }).click();
  await expect(page.getByTestId("dock-about")).toContainText("Terminal sessions");
  await page.keyboard.press("Control+Shift+K");
  const ask = page.getByTestId("quick-ask");
  await ask.getByLabel("Ask on the side").fill("Is this safe to merge?");
  await ask.getByLabel("Ask on the side").press("Enter");
  await expect(ask.getByTestId("side-chat-answer")).toContainText("keep Safari support");
  await ask.getByTestId("send-to-coordinator").click();
  await expect(ask.getByTestId("brief-ask")).toBeVisible();
  return ask;
}

test("quick ask: Escape with its list of choices open closes only the list", async ({ page }) => {
  const ask = await quickAskBrief(page);
  await ask.getByTestId("brief-intent").click();
  await expect(page.getByRole("option", { name: "For context" })).toBeVisible();
  await frames(page);
  await page.keyboard.press("Escape");
  await expect(page.getByRole("option", { name: "For context" })).toHaveCount(0);
  await expect(ask).toBeVisible();
});

test("quick ask: an Escape in the instant its list of choices closes still closes Quick ask", async ({ page }) => {
  const ask = await quickAskBrief(page);
  await ask.getByTestId("brief-intent").click();
  await expect(page.getByRole("option", { name: "For context" })).toBeVisible();
  await frames(page);
  await pressInTheInstant(page, '[role="listbox"][data-state="open"]');
  await page.keyboard.press("Escape");
  await expect(page.getByRole("option", { name: "For context" })).toHaveCount(0);
  await expect(ask).toHaveCount(0);
});

// --- Dialog over dialog: the audit retention dialog, with its confirm over it.

async function resetAudit(page: Page) {
  const r = await fetch(`${DAEMON}/mock/audit-reset`, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" });
  expect(r.ok).toBe(true);
}

async function stackedDialogs(page: Page) {
  await resetAudit(page);
  await open(page, "#/audit-log");
  await expect(page.getByTestId("audit-intro")).toBeVisible();
  await page.getByTestId("audit-retention-change").click();
  await expect(page.getByTestId("audit-retention-dialog")).toBeVisible();
  await page.getByTestId("audit-retention-days").fill("90");
  await page.getByTestId("audit-retention-dialog").getByRole("button", { name: "Save" }).click();
  await expect(page.getByTestId("audit-retention-confirm")).toBeVisible();
  await waitArmed(page, "audit-retention-confirm");
}

test("dialog over dialog: one Escape closes the upper, a second the lower", async ({ page }) => {
  await stackedDialogs(page);
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("audit-retention-confirm")).toHaveCount(0);
  await expect(page.getByTestId("audit-retention-dialog")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("audit-retention-dialog")).toHaveCount(0);
  await resetAudit(page);
});

test("dialog over dialog: an Escape in the instant the upper closes still closes the lower", async ({ page }) => {
  await stackedDialogs(page);
  await pressInTheInstant(page, '[data-testid="audit-retention-confirm"]');
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("audit-retention-confirm")).toHaveCount(0);
  await expect(page.getByTestId("audit-retention-dialog")).toHaveCount(0);
  await resetAudit(page);
});

// --- Drawer with a dialog over it: the Usage drawer's Delete runtime dialog.

async function usageDrawer(page: Page) {
  await fake(page, { attempts: 0 });
  await page.goto("/console/usage?org=org_1");
  await page.getByTestId("usage-row").filter({ hasText: "Priya" }).getByTestId("usage-open").click();
  await expect(page.getByTestId("usage-drawer")).toBeVisible();
  await page.getByTestId("runtime-delete").click();
  await expect(page.getByTestId("delete-runtime")).toBeVisible();
  await waitArmed(page, "delete-runtime");
}

test("dialog over drawer: one Escape closes the dialog, a second the drawer", async ({ page }) => {
  await usageDrawer(page);
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("delete-runtime")).toHaveCount(0);
  await expect(page.getByTestId("usage-drawer")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("usage-drawer")).toHaveCount(0);
});

test("drawer: an Escape in the instant a dialog over it closes still closes the drawer", async ({ page }) => {
  await usageDrawer(page);
  await pressInTheInstant(page, '[data-testid="delete-runtime"]');
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("delete-runtime")).toHaveCount(0);
  await expect(page.getByTestId("usage-drawer")).toHaveCount(0);
});

// --- A busy dialog still ignores Escape.

test("dialog: a busy dialog ignores Escape, then closes when its action ends", async ({ page }) => {
  await open(page, "#/catalogue");
  await page.getByRole("button", { name: "Remove a person…" }).click();
  const dialog = page.getByRole("dialog", { name: "Remove Leo Marsh from Acme Robotics?" });
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Remove Leo" }).click();
  // While it runs the button says "Removing…", so find it by its role in the form.
  await expect(dialog.locator('button[type="submit"]')).toHaveAttribute("aria-busy", "true");
  await page.keyboard.press("Escape");
  await expect(dialog).toBeVisible();
  await expect(dialog).toHaveCount(0);
});
