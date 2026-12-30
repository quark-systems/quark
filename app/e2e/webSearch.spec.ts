// Web search for OpenCode workers (quark-el2), against the demo server's
// stand-in. The engine's part is not built yet; these prove the screen
// against the agreed API shape only.
import { expect, test, type Page } from "@playwright/test";

const DAEMON = "http://127.0.0.1:7392";
const reset = async () => {
  const r = await fetch(`${DAEMON}/mock/web-search-reset`, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" });
  expect(r.ok).toBe(true);
};
const setMode = async (body: object) => {
  const r = await fetch(`${DAEMON}/mock/web-search-mode`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  expect(r.ok).toBe(true);
};
const open = async (page: Page) => {
  await page.goto(`/?daemon=${DAEMON}#/dispatch`);
  await expect(page.getByTestId("dispatch-tab-websearch")).toBeVisible();
  await page.getByTestId("dispatch-tab-websearch").click();
  await expect(page.getByTestId("web-search")).toBeVisible();
};
const state = async () => (await fetch(`${DAEMON}/v1/web-search`)).json();
const patchResponse = (page: Page) =>
  page.waitForResponse((r) => r.url().includes("/v1/web-search") && r.request().method() === "PATCH");

test.beforeEach(reset);
test.afterEach(reset);

test("off without keys: switch, scope line, notices and no key saved", async ({ page }) => {
  await open(page);
  await expect(page.getByTestId("web-search")).toContainText("Only OpenCode workers use it, in all Projects");
  await expect(page.getByTestId("web-search")).toContainText("On reaches workers started, woken or relaunched afterwards");
  await expect(page.getByTestId("web-search")).toContainText("Switching off keeps the saved keys");
  await expect(page.getByTestId("web-search-total")).toHaveText("0 of 500 searches today in all.");
  await expect(page.getByTestId("web-search-no-key-tavily")).toHaveText("No key saved.");
  await expect(page.getByTestId("web-search-no-key-exa")).toHaveText("No key saved.");
  await expect(page.getByTestId("web-search-notice-tavily")).toContainText("Search words go to Tavily");
  await expect(page.getByTestId("web-search-notice-tavily")).toContainText("Its terms do not say clearly whether plain searches are also used to train AI models");
  await expect(page.getByTestId("web-search-policy-tavily")).toBeVisible();
  const input = page.getByTestId("web-search-key-tavily-input");
  await expect(input).toHaveAttribute("type", "password");
  await expect(input).toHaveAttribute("autocomplete", "off");
  await expect(input.locator("xpath=ancestor::*[@class and contains(concat(' ', normalize-space(@class), ' '), ' ph-no-capture ')]").first()).toBeAttached();
});

test("the tab is absent with 404, not_ready and not_in_quark_cloud, and for a Project", async ({ page }) => {
  for (const mode of [{ mode: "missing" }, { unavailable_reason: "not_ready" }, { unavailable_reason: "not_in_quark_cloud" }]) {
    await setMode(mode);
    await page.goto(`/?daemon=${DAEMON}#/dispatch`);
    await expect(page.getByTestId("dispatch-tab-rules")).toBeVisible();
    await expect(page.getByTestId("dispatch-tab-websearch")).toHaveCount(0);
    await page.goto(`/?daemon=${DAEMON}#/dispatch/websearch`);
    await expect(page.getByTestId("dispatch-tab-rules")).toHaveAttribute("data-state", "on");
    await expect(page.getByTestId("dispatch-tab-websearch")).toHaveCount(0);
    await reset();
  }
  await page.goto(`/?daemon=${DAEMON}#/p/quark/settings/dispatch`);
  await expect(page.getByTestId("dispatch-editor")).toBeVisible();
  await expect(page.getByTestId("dispatch-tab-websearch")).toHaveCount(0);
});

test("the tab opens on the address, and the switch notice stands while on too", async ({ page }) => {
  await setMode({ key: { provider: "tavily", saved: true, kept_in: "keychain" }, provider: "tavily", enabled: true });
  await page.goto(`/?daemon=${DAEMON}#/dispatch/websearch`);
  await expect(page.getByTestId("dispatch-tab-websearch")).toHaveAttribute("data-state", "on");
  await expect(page.getByTestId("web-search-switch-notice-tavily")).toContainText("Search words go to Tavily");
  await expect(page.getByTestId("web-search-switch-notice-tavily")).toContainText("Tavily may keep search words");
});

test("the switch cannot be turned on without a provider with a key", async ({ page }) => {
  await open(page);
  await page.getByTestId("web-search-enabled").click();
  await expect(page.getByTestId("web-search-enable-error")).toBeVisible();
  await expect(page.getByTestId("web-search-enabled")).toHaveAttribute("data-state", "unchecked");
  expect((await state()).enabled).toBe(false);
});

test("save a key, pick the provider, turn the switch on; the key is emptied and never returned", async ({ page }) => {
  const consoleLines: string[] = [];
  page.on("console", (m) => consoleLines.push(m.text()));
  await open(page);
  const input = page.getByTestId("web-search-key-tavily-input");
  await input.fill("not-a-real-key");
  await page.getByTestId("web-search-key-save-tavily").click();
  await expect(page.getByTestId("web-search-key-status-tavily")).toContainText("Keychain");
  await expect(input).toHaveValue("");
  const answered = patchResponse(page);
  await page.getByTestId("web-search-provider").click();
  await page.getByRole("option", { name: "Tavily" }).click();
  await answered;
  await expect(page.getByTestId("web-search-switch-notice-tavily")).toContainText("Search words go to Tavily");
  const onAnswered = patchResponse(page);
  await page.getByTestId("web-search-enabled").click();
  await onAnswered;
  await expect(page.getByTestId("web-search-enabled")).toHaveAttribute("data-state", "checked");
  const after = await state();
  expect(after.enabled).toBe(true);
  expect(after.provider).toBe("tavily");
  expect(JSON.stringify(after)).not.toContain("not-a-real-key");
  expect(JSON.stringify(await page.evaluate(() => ({ l: localStorage, s: sessionStorage })))).not.toContain("not-a-real-key");
  expect(consoleLines.join("\n")).not.toContain("not-a-real-key");
});

test("a provider without a key cannot be selected while the switch is on", async ({ page }) => {
  await setMode({ key: { provider: "tavily", saved: true, kept_in: "keychain" } });
  await open(page);
  await page.getByTestId("web-search-provider").click();
  await page.getByRole("option", { name: "Tavily" }).click();
  await page.getByTestId("web-search-enabled").click();
  await expect(page.getByTestId("web-search-enabled")).toHaveAttribute("data-state", "checked");
  await expect(page.getByTestId("web-search")).toContainText("No key saved for Exa");
  await page.getByTestId("web-search-provider").click();
  await expect(page.getByRole("option", { name: "Exa" })).toHaveAttribute("aria-disabled", "true");
  await page.keyboard.press("Escape");
  expect((await state()).provider).toBe("tavily");
});

test("stopped, waiting and the last problem show in words, and Try again clears them", async ({ page }) => {
  await setMode({
    key: { provider: "exa", saved: true, kept_in: "keychain" },
    stopped: { provider: "exa", value: { reason: "quota_used_up", status: 429, at: "2026-12-30T10:00:00Z" } },
    last_problem: { provider: "exa", value: { kind: "too_many_requests", status: 429, at: "2026-12-30T11:00:00Z" } },
    waiting_until: { provider: "exa", value: "2027-01-02T12:00:00Z" },
  });
  await open(page);
  await expect(page.getByTestId("web-search-stopped-exa")).toHaveText("Stopped: the plan or credits at Exa are used up.");
  await expect(page.getByTestId("web-search-last-problem-exa")).toContainText("Exa asked Quark to wait");
  await expect(page.getByTestId("web-search-waiting-exa")).toContainText("Waiting until");
  await page.getByTestId("web-search-retry-exa").click();
  await expect(page.getByTestId("web-search-stopped-exa")).toHaveCount(0);
  expect((await state()).providers.find((p: { id: string }) => p.id === "exa").stopped).toBeNull();
});

test("with no key saved there is no Try again, waiting or last problem, only No key saved once", async ({ page }) => {
  await setMode({
    stopped: { provider: "tavily", value: { reason: "key_refused", status: 401, at: "2026-12-30T10:00:00Z" } },
    last_problem: { provider: "tavily", value: { kind: "timed_out", at: "2026-12-30T11:00:00Z" } },
    waiting_until: { provider: "tavily", value: "2026-12-30T12:00:00Z" },
  });
  await open(page);
  const card = page.getByTestId("web-search-provider-card-tavily");
  await expect(page.getByTestId("web-search-no-key-tavily")).toHaveText("No key saved.");
  await expect(card.getByText("No key saved.")).toHaveCount(1);
  await expect(page.getByTestId("web-search-retry-tavily")).toHaveCount(0);
  await expect(page.getByTestId("web-search-waiting-tavily")).toHaveCount(0);
  await expect(page.getByTestId("web-search-last-problem-tavily")).toHaveCount(0);
});

test("a waiting_until in the past is not shown, and the daily limit reached says no more until anew", async ({ page }) => {
  await setMode({ key: { provider: "tavily", saved: true, kept_in: "keychain" },
    waiting_until: { provider: "tavily", value: "2000-01-01T00:00:00Z" }, searches_today: 500, daily_limit: 500 });
  await open(page);
  await expect(page.getByTestId("web-search-waiting-tavily")).toHaveCount(0);
  await expect(page.getByTestId("web-search-limit-reached")).toHaveText("No more searches until it starts anew.");
});

test("worker hosts off says workers on worker hosts cannot search yet", async ({ page }) => {
  await setMode({ worker_hosts: "off" });
  await open(page);
  await expect(page.getByTestId("web-search")).toContainText("Workers on worker hosts can't search yet");
});

test("the daily limit can be emptied and is saved only when it differs", async ({ page }) => {
  await open(page);
  const field = page.getByTestId("web-search-limit");
  const save = page.getByTestId("web-search-limit-save");
  await expect(save).toBeDisabled();
  await field.fill("");
  await expect(field).toHaveValue("");
  await expect(save).toBeDisabled();
  await field.fill("100");
  await expect(save).toBeEnabled();
  await save.click();
  await expect(page.getByTestId("web-search-total")).toHaveText("0 of 100 searches today in all.");
  await expect(save).toBeDisabled();
  await field.fill("0");
  await save.click();
  await expect(page.getByTestId("web-search-limit-error")).toBeVisible();
  expect((await state()).daily_limit).toBe(100);
});

test("removing the selected provider's key asks first and says searches stop", async ({ page }) => {
  await setMode({ key: { provider: "tavily", saved: true, kept_in: "keychain" }, provider: "tavily", enabled: true });
  await open(page);
  await page.getByTestId("web-search-key-remove-tavily").click();
  await expect(page.getByTestId("web-search-remove-dialog")).toContainText("searches stop");
  await page.getByTestId("web-search-remove-dialog").getByRole("button", { name: "Remove the Tavily key" }).click();
  await expect(page.getByTestId("web-search-no-key-tavily")).toBeVisible();
  expect((await state()).providers.find((p: { id: string }) => p.id === "tavily").key.saved).toBe(false);
});

test("a server error that quotes the key is never shown", async ({ page }) => {
  await page.route("**/v1/web-search/keys/*", async (route) => {
    await route.fulfill({ status: 422, headers: { "access-control-allow-origin": "*", "content-type": "application/json" },
      body: JSON.stringify({ error: { code: "invalid", field: "value", message: "the key not-a-real-key was refused" } }) });
  });
  await open(page);
  await page.getByTestId("web-search-key-tavily-input").fill("not-a-real-key");
  await page.getByTestId("web-search-key-save-tavily").click();
  await expect(page.getByTestId("web-search-key-error-tavily")).toBeVisible();
  await expect(page.getByTestId("web-search-key-error-tavily")).not.toContainText("not-a-real-key");
});

test("403 and 409 show at the control and the state is read again", async ({ page }) => {
  await setMode({ mode: "admin" });
  await open(page);
  await page.getByTestId("web-search-key-tavily-input").fill("not-a-real-key");
  await page.getByTestId("web-search-key-save-tavily").click();
  await expect(page.getByTestId("web-search-key-error-tavily")).toHaveText("Only an administrator can change web search.");
  await setMode({ mode: "ok", key: { provider: "tavily", saved: true, kept_in: "keychain" }, provider: "tavily" });
  await page.reload();
  await page.getByTestId("dispatch-tab-websearch").click();
  await page.route("**/v1/web-search", async (route) => {
    if (route.request().method() === "PATCH")
      return route.fulfill({ status: 409, headers: { "access-control-allow-origin": "*", "content-type": "application/json" },
        body: JSON.stringify({ error: { code: "key_missing", message: "no key" } }) });
    return route.continue();
  });
  const reread = page.waitForResponse((r) => r.url().includes("/v1/web-search") && r.request().method() === "GET");
  await page.getByTestId("web-search-enabled").click();
  await expect(page.getByTestId("web-search-enable-error")).toBeVisible();
  await reread;
});

test("an open listener shows one sentence and no controls", async ({ page }) => {
  await setMode({ unavailable_reason: "open_listener" });
  await open(page);
  await expect(page.getByTestId("web-search")).toContainText("Web search is not available while Quark listens openly.");
  await expect(page.getByTestId("web-search-enabled")).toHaveCount(0);
  await expect(page.getByTestId("web-search-key-tavily-input")).toHaveCount(0);
});

test("a provider the list does not name is shown as it comes", async ({ page }) => {
  await page.route(`${DAEMON}/v1/web-search`, async (route) => {
    if (route.request().method() !== "GET") return route.continue();
    const body = await (await fetch(`${DAEMON}/v1/web-search`)).json();
    body.providers.push({ id: "mystery", name: "Mystery", notice: "Search words go to Mystery.", data_use: "Mystery keeps search words.",
      policy_url: "https://example.test/p", key: { saved: false, kept_in: null, problem: null }, stopped: null, last_problem: null, waiting_until: null, searches_today: 0 });
    await route.fulfill({ headers: { "access-control-allow-origin": "*" }, json: body });
  });
  await open(page);
  await expect(page.getByTestId("web-search-provider-card-mystery")).toContainText("Mystery");
});

test("a failed re-read keeps the section and says it could not be refreshed", async ({ page }) => {
  await open(page);
  const input = page.getByTestId("web-search-key-tavily-input");
  await input.fill("not-a-real-key");
  await page.route(`${DAEMON}/v1/web-search`, async (route) => {
    if (route.request().method() === "GET") return route.fulfill({ status: 500, headers: { "access-control-allow-origin": "*", "content-type": "application/json" }, body: JSON.stringify({ error: { code: "internal", message: "down" } }) });
    return route.continue();
  });
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByTestId("web-search-refresh-error")).toBeVisible();
  await expect(page.getByTestId("web-search")).toBeVisible();
  await expect(input).toHaveValue("not-a-real-key");
  await page.unroute(`${DAEMON}/v1/web-search`);
  await page.getByTestId("web-search-refresh-error").getByRole("button", { name: "Try again" }).click();
  await expect(page.getByTestId("web-search-refresh-error")).toHaveCount(0);
});

test("a stale load does not overtake a newer one", async ({ page }) => {
  let delayNext = false;
  await page.route(`${DAEMON}/v1/web-search`, async (route) => {
    if (route.request().method() !== "GET" || !delayNext) return route.continue();
    delayNext = false;
    const oldBody = await (await fetch(`${DAEMON}/v1/web-search`)).json(); // captured before the change
    await new Promise((r) => setTimeout(r, 600));
    await route.fulfill({ headers: { "access-control-allow-origin": "*" }, json: oldBody });
  });
  await open(page);
  await expect(page.getByTestId("web-search-total")).toHaveText("0 of 500 searches today in all.");
  delayNext = true;
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await setMode({ searches_today: 42 });
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByTestId("web-search-total")).toHaveText("42 of 500 searches today in all.");
  await page.waitForTimeout(700); // the stale answer lands here; it must not win
  await expect(page.getByTestId("web-search-total")).toHaveText("42 of 500 searches today in all.");
});

test("the typed key is dropped when the tab is left, and a save under way puts nothing into the new view", async ({ page }) => {
  await open(page);
  const input = page.getByTestId("web-search-key-tavily-input");
  await input.fill("not-a-real-key");
  await page.getByTestId("dispatch-tab-rules").click();
  await page.getByTestId("dispatch-tab-websearch").click();
  await expect(page.getByTestId("web-search-key-tavily-input")).toHaveValue("");
  // In-flight save: leave mid-save, then let it land.
  let release: () => void = () => undefined;
  const gate = new Promise<void>((r) => { release = r; });
  await page.route("**/v1/web-search/keys/*", async (route) => { await gate; return route.continue(); });
  await page.getByTestId("web-search-key-tavily-input").fill("not-a-real-key");
  await page.getByTestId("web-search-key-save-tavily").click();
  await expect(page.getByTestId("web-search-key-save-tavily")).toBeDisabled();
  await expect(page.getByTestId("web-search-key-tavily-input")).toHaveJSProperty("readOnly", true);
  await page.getByTestId("dispatch-tab-rules").click();
  await page.getByTestId("dispatch-tab-websearch").click();
  release();
  await expect(page.getByTestId("web-search-key-tavily-input")).toHaveValue("");
  await expect(page.getByTestId("web-search-key-error-tavily")).toHaveCount(0);
});

test("not_ready and a 404 hide the section; no secret store shows one sentence, no controls", async ({ page }) => {
  await setMode({ unavailable_reason: "not_ready" });
  await page.goto(`/?daemon=${DAEMON}#/dispatch`);
  await expect(page.getByTestId("dispatch-tab-websearch")).toHaveCount(0);
  await expect(page.getByTestId("web-search")).toHaveCount(0);
  await setMode({ unavailable_reason: "no_secret_store" });
  await page.reload();
  await page.getByTestId("dispatch-tab-websearch").click();
  await expect(page.getByTestId("web-search")).toContainText("place to keep keys");
  await expect(page.getByTestId("web-search-enabled")).toHaveCount(0);
  await setMode({ mode: "missing" });
  await page.reload();
  await expect(page.getByTestId("dispatch-tab-websearch")).toHaveCount(0);
});

test("a failed first load of the section offers Try again, and read-only shows the switch once with no controls", async ({ page }) => {
  let gets = 0;
  await page.route(`${DAEMON}/v1/web-search`, async (route) => {
    if (route.request().method() !== "GET") return route.continue();
    gets++;
    if (gets === 1) return route.continue(); // the offer probe succeeds; the section's own load fails
    return route.fulfill({ status: 500, headers: { "access-control-allow-origin": "*", "content-type": "application/json" }, body: JSON.stringify({ error: { code: "internal", message: "down" } }) });
  });
  await page.goto(`/?daemon=${DAEMON}#/dispatch`);
  await page.getByTestId("dispatch-tab-websearch").click();
  await expect(page.getByTestId("web-search-retry")).toBeVisible();
  await page.unroute(`${DAEMON}/v1/web-search`);
  await page.getByTestId("web-search-retry").click();
  await expect(page.getByTestId("web-search")).toBeVisible();
  await setMode({ mode: "readonly", provider: "tavily", enabled: true });
  await page.reload();
  await page.getByTestId("dispatch-tab-websearch").click();
  await expect(page.getByTestId("web-search-enabled")).toHaveText("On");
  await expect(page.getByTestId("web-search-key-tavily-input")).toHaveCount(0);
  await expect(page.getByTestId("web-search-limit-save")).toHaveCount(0);
});

test("audit log filters web search actions and words them", async ({ page }) => {
  const person = { kind: "person", issuer: "iss", subject: "sub", name: "Ada Lovelace", email: null, proof: "oidc", proven: true };
  const mk = (seq: number, action: string, target_id: string) => ({
    seq, id: `audit-${seq}`, format_version: 1, unknown_format: false, ts: "2026-12-30T10:00:00Z",
    action, result: "done", target_kind: "web_search", target_id, project_id: null,
    actor: person, accountable: { ...person, source: "asked" }, before: null, after: null, count: null,
  });
  await page.route("**/v1/audit-log/search", async (route) => {
    const all = [mk(61, "web_search.provider_changed", "tavily->exa"), mk(60, "web_search.key_saved", "tavily"), mk(59, "secret.create", "sec_1")];
    const body = JSON.parse(route.request().postData() ?? "{}") as { action?: string };
    const entries = body.action ? all.filter((e) => e.action.startsWith(body.action)) : all;
    await route.fulfill({ headers: { "access-control-allow-origin": "*" }, json: {
      entries, has_more: false, next_cursor: null, retention_days: 365, pruned: null } });
  });
  await page.goto(`/?daemon=${DAEMON}#/audit-log`);
  await expect(page.getByTestId("audit-entry")).toHaveCount(3);
  await page.getByTestId("audit-filter-action").click();
  await page.getByRole("option", { name: "Web search actions" }).click();
  await expect(page.getByTestId("audit-entry")).toHaveCount(2);
  await expect(page.getByTestId("audit-list")).toContainText("Changed the web search provider from Tavily to Exa");
  await expect(page.getByTestId("audit-list")).toContainText("Saved a key for Tavily");
});

test("the address, the palette and a Project Settings row each open the tab", async ({ page }) => {
  await page.goto(`/?daemon=${DAEMON}#/dispatch/websearch`);
  await expect(page.getByTestId("dispatch-tab-websearch")).toHaveAttribute("data-state", "on");
  await page.goto(`/?daemon=${DAEMON}#/`);
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.keyboard.press("Control+p");
  await page.getByPlaceholder("Jump to a project, task, decision or pull request…").fill("web search");
  await page.getByRole("option", { name: /Web search/ }).click();
  await expect(page).toHaveURL(/#\/dispatch\/websearch$/);
  await expect(page.getByTestId("dispatch-tab-websearch")).toHaveAttribute("data-state", "on");
  await page.goto(`/?daemon=${DAEMON}#/p/quark/settings/dispatch`);
  await page.getByTestId("settings-search").locator("input").fill("tavily");
  await expect(page.getByTestId("setting-web-search")).toBeVisible();
  await expect(page.getByTestId("setting-web-search")).toContainText("one setting for all Projects");
  await page.getByTestId("setting-web-search-open").click();
  await expect(page).toHaveURL(/#\/dispatch\/websearch$/);
});

test("the palette and the row are absent with 404 and not_ready, at 390px too", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  for (const mode of [{ mode: "missing" }, { unavailable_reason: "not_ready" }]) {
    await setMode(mode);
    await page.goto(`/?daemon=${DAEMON}#/`);
    await expect(page.getByTestId("project-card").first()).toBeVisible();
    await page.keyboard.press("Control+p");
    await page.getByPlaceholder("Jump to a project, task, decision or pull request…").fill("web search");
    await expect(page.getByRole("option", { name: /Web search/ })).toHaveCount(0);
    await page.keyboard.press("Escape");
    await page.goto(`/?daemon=${DAEMON}#/p/quark/settings/dispatch`);
    await page.getByTestId("settings-search").locator("input").fill("web search");
    await expect(page.getByTestId("setting-web-search")).toHaveCount(0);
    await reset();
  }
});
