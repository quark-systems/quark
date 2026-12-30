// Who is accountable and what started the work: a task view and Project settings
// with mocked started_by / accountable snapshots, including the quiet case.
import { expect, test, type Page, type Response } from "@playwright/test";
import { findOverflows } from "./overflow";

// waitForResponse resolves when the answer comes in, not when React
// has worked it in and drawn it. Wait for the response to finish, then
// two animation frames and a zero timeout after them (as in audit.spec).
const settle = async (page: Page, response: Response) => {
  await response.finished();
  await page.evaluate(async () => {
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    await new Promise((r) => setTimeout(r, 0));
  });
};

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

const openWhy = async (page: Page, hash: string) => {
  await open(page, hash);
  await page.getByRole("tab", { name: "Why this agent" }).click();
  await expect(page.getByTestId("why-this-agent")).toBeVisible();
};

test("agent starts: a worker's starts, newest first, the rest behind Show more", async ({ page }) => {
  await openWhy(page, "#/t/attr-signed-in-asker");
  const starts = page.getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  const first = starts.getByTestId("agent-start").first();
  await expect(first).toContainText("Worker");
  await expect(first).toContainText("relaunched");
  await expect(first).toContainText("Grace Hopper");
  await expect(first).toContainText("claude-code · sonnet");
  await expect(starts).toContainText("Reviewer");
  await expect(starts).toContainText("Quark · review");
  // The generation id and person ids are never shown.
  await expect(starts).not.toContainText("gen-");
  await expect(starts).not.toContainText("per_");
  await page.screenshot({ path: "test-results/agent-starts-worker.png" });
  await starts.getByRole("button", { name: "Show more" }).click();
  // Ten starts now: the not-known one between them shows plain too.
  await expect(starts.getByTestId("agent-start")).toHaveCount(10);
  await expect(starts).toContainText("Verifier");
  await expect(starts).toContainText("Quark · verification");
  await page.screenshot({ path: "test-results/agent-starts-worker-more.png" });
});

test("agent starts: Show more asks the next page with before when the held page is used up", async ({ page }) => {
  const ada = { id: "per_ada", name: "Ada Lovelace", proof: "quark_cloud" };
  let seen: string[] = [];
  await page.route("**/v1/projects/attribution/agents*", async (r) => {
    const url = r.request().url();
    const before = new URL(url).searchParams.get("before");
    seen.push(url);
    // Full pages of 200 entries with one coordinator start each and
    // workers behind them: in Settings (coordinatorOnly) the first
    // load stops at the three-page budget with three rows, so
    // "Show more" must ask the next page by its cursor.
    const start = before ? Number(before.split("-").pop()) + 1 : 1;
    const entries = Array.from({ length: 200 }, (_, i) => {
      const n = start + i;
      const isCoordinator = (n - 1) % 200 === 0;
      return { id: `synth-${n}`, project_id: "attribution", task_id: isCoordinator ? null : "attr-signed-in-asker",
        kind: isCoordinator ? "coordinator" : "worker", generation: `synth-${n}`, cause: "spawn",
        started_by: isCoordinator ? { kind: "person", person: ada } : { kind: "coordinator" },
        accountable: isCoordinator ? { source: "asked", person: ada } : { source: "not_known" },
        harness: "claude-code", model: "sonnet",
        started_at: new Date(Date.now() - n * 60_000).toISOString() };
    });
    await r.fulfill({ status: 200, json: entries });
  });
  await open(page, "#/p/attribution/settings/coordinator");
  const starts = page.getByTestId("setting-agent").getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(3);
  await starts.getByRole("button", { name: "Show more" }).click();
  await expect(starts.getByTestId("agent-start")).toHaveCount(6);
  expect(seen.some((u) => new URL(u).searchParams.get("before") === "synth-600")).toBe(true);
});

test("agent starts: the coordinator's own starts in Project settings", async ({ page }) => {
  await open(page, "#/p/attribution/settings/coordinator");
  const row = page.getByTestId("setting-agent");
  await expect(row).toBeVisible();
  const starts = row.getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  await expect(starts.getByTestId("agent-start").first()).toContainText("Coordinator");
  // Only coordinator entries, even though the Project has other agents' starts.
  await expect(starts).not.toContainText("Worker");
  await expect(starts).not.toContainText("Reviewer");
  await row.scrollIntoViewIfNeeded();
  await page.screenshot({ path: "test-results/agent-starts-settings.png" });
  await starts.getByRole("button", { name: "Show more" }).click();
  await expect(starts.getByTestId("agent-start")).toHaveCount(10);
});

test("agent starts: changing the agent shows the new coordinator start on the open page", async ({ page }) => {
  let agentRequests = 0;
  page.on("request", (r) => { if (r.url().includes("/agents")) agentRequests++; });
  await open(page, "#/p/attribution-change/settings/coordinator");
  const section = page.getByTestId("setting-agent");
  const starts = section.getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  const before = agentRequests;
  await section.getByTestId("change-agent").click();
  const form = section.getByTestId("change-agent-form");
  await form.getByLabel("Model", { exact: true }).fill("opus");
  await form.getByTestId("change-agent-save").click();
  // The new coordinator start (model opus) appears without leaving.
  // Honest bound: each state change re-reads at most three times, and
  // this switch shows at most three states after requested.
  await expect(starts.getByTestId("agent-start").first()).toContainText("opus", { timeout: 10000 });
  expect(agentRequests - before).toBeLessThanOrEqual(9);
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
});

test("agent starts: restarting the coordinator shows its new start, although a worker start came first", async ({ page }) => {
  let agentRequests = 0;
  page.on("request", (r) => { if (r.url().includes("/agents")) agentRequests++; });
  await open(page, "#/p/attribution-restart/settings/coordinator");
  const section = page.getByTestId("setting-agent");
  const starts = section.getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  const before = agentRequests;
  await section.getByTestId("restart-coordinator").click();
  await expect(starts.getByTestId("agent-start").first()).toContainText("relaunched", { timeout: 10000 });
  await expect(starts.getByTestId("agent-start").first()).toContainText("Ada Lovelace");
  // Honest bound: each state change re-reads at most three times, and
  // this restart shows at most three states after requested.
  expect(agentRequests - before).toBeLessThanOrEqual(9);
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
});

test("agent starts: a restart whose start lands after 7s still shows on the open page", async ({ page }) => {
  const slow = await fetch(`${DAEMON}/mock/restart-slow`, { method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ pid: "attribution-slow" }) });
  expect(slow.ok).toBe(true);
  await open(page, "#/p/attribution-slow/settings/coordinator");
  const section = page.getByTestId("setting-agent");
  const starts = section.getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  await section.getByTestId("restart-coordinator").click();
  // The new session starts only after 7 seconds, past the first
  // re-read round: the later state change must re-read again.
  await expect(starts.getByTestId("agent-start").first()).toContainText("relaunched", { timeout: 15000 });
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
});

test("agent starts: settings show the changed model when the switch is first seen at starting", async ({ page }) => {
  let putSeen = false;
  let forced = false;
  await page.route("**/v1/coordinators/*/agent", async (r) => { if (r.request().method() === "PUT") putSeen = true; await r.continue(); });
  await page.route("**/v1/coordinators/*/context", async (r) => {
    if (putSeen && !forced) {
      forced = true;
      const resp = await r.fetch();
      const body = await resp.json() as { switch?: { state: string } | null };
      if (body.switch) body.switch.state = "starting";
      return r.fulfill({ status: 200, json: body });
    }
    await r.continue();
  });
  await open(page, "#/p/attribution-firstseen/settings/coordinator");
  const section = page.getByTestId("setting-agent");
  const starts = section.getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  await section.getByTestId("change-agent").click();
  const form = section.getByTestId("change-agent-form");
  await form.getByLabel("Model", { exact: true }).fill("opus");
  await form.getByTestId("change-agent-save").click();
  await expect(section.locator("dd").first()).toHaveText("claude-code");
  await expect(section).toContainText("opus");
  await expect(starts.getByTestId("agent-start").first()).toContainText("opus", { timeout: 10000 });
});

test("agent starts: a switch first seen already done still shows the new model and start", async ({ page }) => {
  // A fresh Project with no switch at all: the first answer holds none.
  const pid = await page.evaluate(async () => {
    const r = await fetch("http://127.0.0.1:7392/v1/projects", { method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ name: "First seen done", repos: [{ url: "git@github.com:quark-systems/quark.git" }], agent_config: { harness: "claude-code", model: null } }) });
    return (await r.json() as { id: string }).id;
  });
  let putSeen = false;
  let forced = false;
  await page.route("**/v1/coordinators/*/agent", async (r) => { if (r.request().method() === "PUT") putSeen = true; await r.continue(); });
  await page.route("**/v1/coordinators/*/context", async (r) => {
    if (putSeen && !forced) {
      forced = true;
      const resp = await r.fetch();
      const body = await resp.json() as { switch?: { state: string } | null };
      if (body.switch) body.switch.state = "done";
      return r.fulfill({ status: 200, json: body });
    }
    await r.continue();
  });
  await open(page, `#/p/${pid}/settings/coordinator`);
  const section = page.getByTestId("setting-agent");
  const starts = section.getByTestId("agent-starts");
  await expect(section).toBeVisible();
  await section.getByTestId("change-agent").click();
  const form = section.getByTestId("change-agent-form");
  await form.getByLabel("Model", { exact: true }).fill("opus");
  await form.getByTestId("change-agent-save").click();
  // The first answer after the change already says "done": the
  // baseline (no switch) must still make it count.
  await expect(section.locator("dd").first()).toHaveText("claude-code");
  await expect(section).toContainText("opus");
  await expect(starts.getByTestId("agent-start").first()).toContainText("opus", { timeout: 10000 });
});

test("agent starts: opening settings with a switch long done asks the starts once", async ({ page }) => {
  // A fresh Project whose switch already finished before the page opens.
  const pid = await page.evaluate(async () => {
    const r = await fetch("http://127.0.0.1:7392/v1/projects", { method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ name: "Done switch", repos: [{ url: "git@github.com:quark-systems/quark.git" }], agent_config: { harness: "claude-code", model: null } }) });
    const proj = await r.json() as { id: string };
    await fetch(`http://127.0.0.1:7392/v1/coordinators/${proj.id}/agent`, { method: "PUT", headers: { "content-type": "application/json" },
      body: JSON.stringify({ harness: "claude-code", model: "opus", effort: null, pool: null }) });
    for (;;) {
      const c = await (await fetch(`http://127.0.0.1:7392/v1/coordinators/${proj.id}/context`)).json() as { switch?: { state: string } | null };
      if (c.switch?.state === "done") break;
      await new Promise((r) => setTimeout(r, 100));
    }
    return proj.id;
  });
  let agentRequests = 0;
  page.on("request", (r) => { if (r.url().includes(`${DAEMON}/v1/projects/`) && r.url().includes("/agents")) agentRequests++; });
  const context = page.waitForResponse((r) => r.url().includes("/context"));
  await open(page, `#/p/${pid}/settings/coordinator`);
  const starts = page.getByTestId("setting-agent").getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await expect(starts.getByTestId("agent-start").first()).toContainText("opus");
  await settle(page, await context);
  expect(agentRequests).toBe(1);
});

test("agent starts: a failed re-read after a restart keeps the list and Show more", async ({ page }) => {
  await open(page, "#/p/attribution-restart/settings/coordinator");
  const section = page.getByTestId("setting-agent");
  const starts = section.getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  let failed = 0;
  await page.route("**/v1/projects/attribution-restart/agents*", async (r) => {
    failed++;
    return r.fulfill({ status: 500, json: { error: { code: "boom", message: "no" } } });
  });
  await section.getByTestId("restart-coordinator").click();
  await expect.poll(() => failed, { timeout: 10000 }).toBe(3);
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  await expect(starts.getByRole("button", { name: "Show more" })).toBeVisible();
  await expect(starts).not.toContainText("Couldn");
});

test("agent starts: a busy Project still finds the coordinator's starts", async ({ page }) => {
  const limits: string[] = [];
  page.on("request", (r) => { if (r.url().includes("/agents")) limits.push(r.url()); });
  await open(page, "#/p/attribution-busy/settings/coordinator");
  const starts = page.getByTestId("setting-agent").getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await expect(starts.getByTestId("agent-start")).toHaveCount(2);
  await expect(starts.getByTestId("agent-start").first()).toContainText("Coordinator");
  await expect(starts).not.toContainText("Worker");
  expect(limits.some((u) => new URL(u).searchParams.get("limit") === "200")).toBe(true);
});

test("agent starts: plain starts show at once, newest five, the rest behind Show more", async ({ page }) => {
  // The first five are plain wakes: they show as plain starts, with no person.
  await openWhy(page, "#/t/attr-quiet-budget");
  const starts = page.getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  await expect(starts.getByTestId("agent-start").first()).toContainText("woken");
  await expect(starts).not.toContainText("This computer");
  await expect(starts).not.toContainText("Accountable");
  await expect(starts.getByRole("button", { name: "Show more" })).toBeVisible();
  await starts.getByRole("button", { name: "Show more" }).click();
  await expect(starts.getByTestId("agent-start")).toHaveCount(10);
  await starts.getByRole("button", { name: "Show more" }).click();
  await expect(starts.getByTestId("agent-start")).toHaveCount(15);
  await starts.getByRole("button", { name: "Show more" }).click();
  await expect(starts.getByTestId("agent-start")).toHaveCount(18);
  await expect(starts).toContainText("Ada Lovelace");
  // Twenty plain starts show the same way, not nothing.
  await openWhy(page, "#/t/attr-quiet-20");
  await expect(page.getByTestId("agent-starts")).toBeVisible();
  await expect(page.getByTestId("agent-starts").getByTestId("agent-start")).toHaveCount(5);
});

test("agent starts: a failed Show more keeps the list, with a quiet line", async ({ page }) => {
  // One full page of 200 (five coordinator starts, the rest workers):
  // in Settings "Show more" must fetch, fail, and keep what is shown.
  const ada = { id: "per_ada", name: "Ada Lovelace", proof: "quark_cloud" };
  let requests = 0;
  await page.route("**/v1/projects/attribution/agents*", async (r) => {
    requests++;
    if (requests > 1) return r.fulfill({ status: 500, json: { error: { code: "boom", message: "no" } } });
    const entries = Array.from({ length: 200 }, (_, i) => {
      const n = i + 1;
      const isCoordinator = n <= 5;
      return { id: `fail-${n}`, project_id: "attribution", task_id: isCoordinator ? null : "attr-signed-in-asker",
        kind: isCoordinator ? "coordinator" : "worker", generation: `fail-${n}`, cause: "spawn",
        started_by: isCoordinator ? { kind: "person", person: ada } : { kind: "coordinator" },
        accountable: isCoordinator ? { source: "asked", person: ada } : { source: "not_known" },
        harness: "claude-code", model: "sonnet", started_at: new Date(Date.now() - n * 60_000).toISOString() };
    });
    await r.fulfill({ status: 200, json: entries });
  });
  await open(page, "#/p/attribution/settings/coordinator");
  const starts = page.getByTestId("setting-agent").getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  await starts.getByRole("button", { name: "Show more" }).click();
  await expect(starts).toContainText("Couldn’t load more starts");
  await expect(starts.getByRole("button", { name: "Retry" })).toBeVisible();
  await expect(starts.getByRole("button", { name: "Show more" })).toHaveCount(0);
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
});

test("agent starts: a held Show more answer does not land after a re-read starts", async ({ page }) => {
  const ada = { id: "per_ada", name: "Ada Lovelace", proof: "quark_cloud" };
  let releaseHeld: (() => void) | null = null;
  let heldSeen = false;
  let firstPages = 0;
  await page.route("**/v1/projects/*/agents*", async (r) => {
    const url = new URL(r.request().url());
    if (!url.searchParams.has("task_id")) {
      const start = url.searchParams.get("before") ? Number(url.searchParams.get("before")!.split("-").pop()) + 1 : 1;
      const entries = Array.from({ length: 200 }, (_, i) => {
        const n = start + i;
        const isCoordinator = (n - 1) % 200 < 5;
        return { id: `hold-${n}`, project_id: "attribution", task_id: isCoordinator ? null : "attr-signed-in-asker",
          kind: isCoordinator ? "coordinator" : "worker", generation: `hold-${n}`, cause: "spawn",
          started_by: isCoordinator ? { kind: "person", person: ada } : { kind: "coordinator" },
          accountable: isCoordinator ? { source: "asked", person: ada } : { source: "not_known" },
          harness: "claude-code", model: "sonnet", started_at: new Date(Date.now() - n * 60_000).toISOString() };
      });
      if (start > 1) {
        heldSeen = true;
        await new Promise<void>((res) => { releaseHeld = res; });
      } else firstPages++;
      return r.fulfill({ status: 200, json: entries });
    }
    await r.continue();
  });
  await open(page, "#/p/attribution-restart/settings/coordinator");
  const starts = page.getByTestId("setting-agent").getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
  await starts.getByRole("button", { name: "Show more" }).click();
  await expect.poll(() => heldSeen).toBe(true);
  // Restart in the same mount: the coordinator changes, so a re-read
  // starts while "Show more" is still held. Its answer must not land.
  const heldResponse = page.waitForResponse((resp) => resp.url().includes("before="));
  await page.getByTestId("setting-agent").getByTestId("restart-coordinator").click();
  await expect.poll(() => firstPages).toBeGreaterThanOrEqual(2); // the re-read asked again
  releaseHeld!();
  // Only look once the released answer has really been handled.
  const resp = await heldResponse;
  await settle(page, resp);
  await expect(starts.getByTestId("agent-start")).toHaveCount(5);
});

test("agent starts: a lone first start stays quiet when the task changes and the list is re-read", async ({ page }) => {
  let agentRequests = 0;
  page.on("request", (r) => { if (r.url().includes("/agents") && r.url().includes("task_id=unsigned-single")) agentRequests++; });
  const initial = page.waitForResponse((r) => r.url().includes("/agents") && r.url().includes("task_id=unsigned-single"));
  await openWhy(page, "#/t/unsigned-single");
  await settle(page, await initial);
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await expect(page.getByTestId("agent-starts")).toHaveCount(0);
  const before = agentRequests;
  const reread = page.waitForResponse((r) => r.url().includes("/agents") && r.url().includes("task_id=unsigned-single"));
  const relaunch = await page.request.post(`${DAEMON}/v1/tasks/unsigned-single:relaunch`);
  expect(relaunch.ok()).toBe(true);
  await settle(page, await reread);
  expect(agentRequests).toBeGreaterThan(before);
  await expect(page.getByTestId("agent-starts")).toHaveCount(0);
});

test("agent starts: from a shown list to a lone first start, nothing shows", async ({ page }) => {
  await openWhy(page, "#/t/unsigned-worker");
  await expect(page.getByTestId("agent-starts").getByTestId("agent-start")).toHaveCount(2);
  const answer = page.waitForResponse((r) => r.url().includes("/agents") && r.url().includes("task_id=unsigned-single"));
  await openWhy(page, "#/t/unsigned-single");
  await settle(page, await answer);
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await expect(page.getByTestId("agent-starts")).toHaveCount(0);
});

test("agent starts: a lone first start followed by a relaunch shows both", async ({ page }) => {
  const plain = (id: string, cause: string) => ({
    id, project_id: "unsigned", task_id: "unsigned-single", kind: "worker", generation: id, cause,
    started_by: { kind: "coordinator" },
    accountable: { source: "declared", person: { id: "per_1", name: null, proof: "declared" } },
    harness: "opencode", model: "genesis/glimmer", started_at: new Date().toISOString(),
  });
  let relaunched = false;
  await page.route("**/v1/projects/unsigned/agents*", async (r) => {
    await r.fulfill({ status: 200, json: relaunched ? [plain("gen-relaunch", "relaunch"), plain("gen-spawn", "spawn")] : [plain("gen-spawn", "spawn")] });
  });
  await openWhy(page, "#/t/unsigned-single");
  await expect(page.getByTestId("agent-starts")).toHaveCount(0);
  const reread = page.waitForResponse((r) => r.url().includes("/agents") && r.url().includes("task_id=unsigned-single"));
  const relaunch = await page.request.post(`${DAEMON}/v1/tasks/unsigned-single:relaunch`);
  expect(relaunch.ok()).toBe(true);
  relaunched = true;
  await settle(page, await reread);
  const starts = page.getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(2);
  await expect(starts.getByTestId("agent-start").first()).toContainText("relaunched");
});

test("agent starts: a shown lone first start stays when Show more reaches the end", async ({ page }) => {
  // One plain coordinator spawn, then 999 workers: the first load
  // stops at the three-page budget, so the start shows with
  // "Show more". Reading to the end must not make it vanish.
  const TOTAL = 1000;
  await page.route("**/v1/projects/unsigned-single-coord/agents*", async (r) => {
    const url = new URL(r.request().url());
    const start = url.searchParams.get("before") ? Number(url.searchParams.get("before")!.split("-").pop()) + 1 : 1;
    const entries = Array.from({ length: Math.min(200, TOTAL - start + 1) }, (_, i) => {
      const n = start + i;
      const isCoordinator = n === 1;
      return { id: `stay-${n}`, project_id: "unsigned-single-coord", task_id: isCoordinator ? null : "unsigned-single",
        kind: isCoordinator ? "coordinator" : "worker", generation: `stay-${n}`, cause: isCoordinator ? "spawn" : "relaunch",
        started_by: { kind: "coordinator" },
        accountable: { source: "declared", person: { id: "per_1", name: null, proof: "declared" } },
        harness: "opencode", model: "genesis/glimmer", started_at: new Date(Date.now() - n * 60_000).toISOString() };
    });
    await r.fulfill({ status: 200, json: entries });
  });
  await open(page, "#/p/unsigned-single-coord/settings/coordinator");
  const starts = page.getByTestId("setting-agent").getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(1);
  await expect(starts.getByRole("button", { name: "Show more" })).toBeVisible();
  await starts.getByRole("button", { name: "Show more" }).click();
  await expect(starts.getByTestId("agent-start")).toHaveCount(1);
  await expect(starts.getByRole("button", { name: "Show more" })).toHaveCount(0);
});

test("agent starts: no sign-in at 390px with a long model name stays inside its box", async ({ page }) => {
  const LONG_MODEL = "genesis/glimmer-with-a-very-long-model-name-that-does-not-fit-on-one-line";
  const entries = (taskId: string | null, kind: string, first: boolean) => Array.from({ length: 2 }, (_, i) => ({
    id: `long-${kind}-${i}`, project_id: "unsigned", task_id: taskId, kind, generation: `long-${i}`,
    cause: i === 0 ? "relaunch" : "spawn", started_by: { kind: "coordinator" },
    accountable: { source: "declared", person: { id: "per_1", name: null, proof: "declared" } },
    harness: "opencode", model: LONG_MODEL, started_at: new Date(Date.now() - (i + 1) * 60_000).toISOString(),
  }));
  await page.route("**/v1/projects/unsigned/agents*", async (r) => {
    const url = new URL(r.request().url());
    await r.fulfill({ status: 200, json: url.searchParams.get("task_id") ? entries("unsigned-worker", "worker", true) : entries(null, "coordinator", false) });
  });
  await page.setViewportSize({ width: 390, height: 800 });
  await openWhy(page, "#/t/unsigned-worker");
  await expect(page.getByTestId("agent-starts").getByTestId("agent-start")).toHaveCount(2);
  expect(await findOverflows(page)).toEqual([]);
  await expect.poll(async () => page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  await open(page, "#/p/unsigned/settings/coordinator");
  await expect(page.getByTestId("setting-agent").getByTestId("agent-starts").getByTestId("agent-start")).toHaveCount(2);
  expect(await findOverflows(page)).toEqual([]);
  await expect.poll(async () => page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
});

test("agent starts: names keep their full width at 390px", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  await openWhy(page, "#/t/attr-signed-in-asker");
  const starts = page.getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  const cut = await starts.evaluate((el) => {
    const spans = [...el.querySelectorAll("span")];
    const isCut = (name: string) => {
      const s = spans.find((x) => x.textContent === name)!;
      return s.scrollWidth > s.clientWidth + 1;
    };
    return { grace: isCut("Grace Hopper"), ada: isCut("Ada Lovelace") };
  });
  expect(cut).toEqual({ grace: false, ada: false });
  await expect.poll(async () => page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
});

test("agent starts: declared and not-known starts show plain, with no person", async ({ page }) => {
  await openWhy(page, "#/t/attr-quiet");
  const starts = page.getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await expect(starts.getByTestId("agent-start")).toHaveCount(2);
  await expect(starts.getByTestId("agent-start").first()).toContainText("started");
  await expect(starts.getByTestId("agent-start").last()).toContainText("woken");
  await expect(starts).not.toContainText("This computer");
  await expect(starts).not.toContainText("Accountable");
  await expect(starts).not.toContainText("Started by");
  // The Project's coordinator starts (declared and not known) show plain too.
  await open(page, "#/p/attribution-quiet/settings/coordinator");
  await expect(page.getByTestId("setting-agent")).toBeVisible();
  await expect(page.getByTestId("agent-starts")).toHaveCount(0);
});

test("agent starts: no sign-in shows when and why, with no person", async ({ page }) => {
  await openWhy(page, "#/t/unsigned-worker");
  const starts = page.getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await expect(starts.getByTestId("agent-start")).toHaveCount(2);
  const first = starts.getByTestId("agent-start").first();
  await expect(first).toContainText("Worker");
  await expect(first).toContainText("relaunched");
  await expect(first).toContainText("opencode · genesis/glimmer");
  await expect(starts).toContainText("started");
  await expect(starts).not.toContainText("This computer");
  await expect(starts).not.toContainText("Accountable");
  await expect(starts).not.toContainText("Started by");
  await expect(starts).not.toContainText("per_");
  await expect(starts).not.toContainText("gen_");
  await page.screenshot({ path: "test-results/agent-starts-unsigned.png" });
  // A lone first start stays quiet; a lone relaunch shows.
  await openWhy(page, "#/t/unsigned-single");
  await expect(page.getByTestId("worker-view")).toBeVisible();
  await expect(page.getByTestId("agent-starts")).toHaveCount(0);
  await openWhy(page, "#/t/unsigned-relaunch");
  await expect(page.getByTestId("agent-starts").getByTestId("agent-start")).toHaveCount(1);
  await expect(page.getByTestId("agent-starts")).toContainText("relaunched");
  // Mixed: the signed-in start keeps its person, the plain one has none.
  await openWhy(page, "#/t/unsigned-mixed");
  const mixed = page.getByTestId("agent-starts");
  await expect(mixed.getByTestId("agent-start")).toHaveCount(2);
  await expect(mixed.getByTestId("agent-start").first()).toContainText("Ada Lovelace");
  await expect(mixed.getByTestId("agent-start").last()).not.toContainText("Ada Lovelace");
  await expect(mixed.getByTestId("agent-start").last()).not.toContainText("This computer");
  // Settings: the coordinator's plain starts, and a lone first start quiet.
  await open(page, "#/p/unsigned/settings/coordinator");
  const coord = page.getByTestId("setting-agent").getByTestId("agent-starts");
  await expect(coord.getByTestId("agent-start")).toHaveCount(2);
  await expect(coord.getByTestId("agent-start").first()).toContainText("Coordinator");
  await expect(coord.getByTestId("agent-start").first()).toContainText("woken");
  await expect(coord).not.toContainText("This computer");
  await expect(coord).not.toContainText("Accountable");
  await page.screenshot({ path: "test-results/agent-starts-unsigned-settings.png" });
  await open(page, "#/p/unsigned-single-coord/settings/coordinator");
  await expect(page.getByTestId("setting-agent")).toBeVisible();
  await expect(page.getByTestId("agent-starts")).toHaveCount(0);
});

test("agent starts: a lone first plain start with a further page still shows", async ({ page }) => {
  // Full pages of workers with one plain coordinator spawn each: the
  // first load uses the three-page budget without reaching the end,
  // so the list shows (with Show more) instead of saying nothing.
  await page.route("**/v1/projects/unsigned-single-coord/agents*", async (r) => {
    const url = new URL(r.request().url());
    const start = url.searchParams.get("before") ? Number(url.searchParams.get("before")!.split("-").pop()) + 1 : 1;
    const entries = Array.from({ length: 200 }, (_, i) => {
      const n = start + i;
      const isCoordinator = (n - 1) % 200 === 0;
      return { id: `page-${n}`, project_id: "unsigned-single-coord", task_id: isCoordinator ? null : "unsigned-single",
        kind: isCoordinator ? "coordinator" : "worker", generation: `page-${n}`, cause: isCoordinator ? "spawn" : "relaunch",
        started_by: { kind: "coordinator" },
        accountable: { source: "declared", person: { id: "per_1", name: null, proof: "declared" } },
        harness: "opencode", model: "genesis/glimmer", started_at: new Date(Date.now() - n * 60_000).toISOString() };
    });
    await r.fulfill({ status: 200, json: entries });
  });
  await open(page, "#/p/unsigned-single-coord/settings/coordinator");
  const starts = page.getByTestId("setting-agent").getByTestId("agent-starts");
  await expect(starts.getByTestId("agent-start")).toHaveCount(3);
  await expect(starts.getByRole("button", { name: "Show more" })).toBeVisible();
});

test("agent starts: an older daemon shows nothing, a failure shows one quiet line", async ({ page }) => {
  const oldDaemon = page.waitForResponse((r) => r.url().includes("/agents") && r.url().includes("task_id=attr-404"));
  await openWhy(page, "#/t/attr-404");
  await settle(page, await oldDaemon);
  await expect(page.getByTestId("agent-starts")).toHaveCount(0);
  await expect(page.getByTestId("why-this-agent")).not.toContainText("Couldn");
  await openWhy(page, "#/t/attr-error");
  const starts = page.getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await expect(starts).toContainText("Couldn");
  await expect(starts.getByRole("button", { name: "Retry" })).toBeVisible();
  await expect(starts.getByTestId("agent-start")).toHaveCount(0);
});

test("agent starts: a very long person name stays inside its box at 390px", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  await openWhy(page, "#/t/attr-long-name");
  const starts = page.getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await expect(starts).toContainText("An extraordinarily long name");
  // Only a name longer than the whole line is cut.
  const cut = await starts.evaluate((el) => {
    const name = [...el.querySelectorAll("span")].find((s) => s.textContent!.startsWith("An extraordinarily"))!;
    return name.scrollWidth > name.clientWidth + 1;
  });
  expect(cut).toBe(true);
  await expect.poll(async () => page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  expect(await findOverflows(page)).toEqual([]);
  await page.screenshot({ path: "test-results/agent-starts-long-name-390.png" });
});

test("agent starts: dark, worker view and settings", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  await openWhy(page, "#/t/attr-signed-in-asker");
  await expect(page.getByTestId("agent-starts")).toBeVisible();
  await page.screenshot({ path: "test-results/agent-starts-worker-dark.png" });
  await open(page, "#/p/attribution/settings/coordinator");
  const starts = page.getByTestId("setting-agent").getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await page.getByTestId("setting-agent").scrollIntoViewIfNeeded();
  await page.screenshot({ path: "test-results/agent-starts-settings-dark.png" });
});

test("Project settings: a Project with nothing recorded says one 'Not known' line", async ({ page }) => {
  await open(page, "#/p/quark/settings");
  const row = page.getByTestId("setting-started");
  await expect(row).toBeVisible();
  await expect(row.getByTestId("attribution")).toHaveText(/Not known/);
  await expect(row.getByTestId("attribution").locator("div")).toHaveCount(0);
});
