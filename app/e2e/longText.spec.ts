// Long text never runs out of its box (docs/design-system/README.md, "Long text"). The demo daemon
// seeds a Project whose names, titles, questions, options, paths and URLs are all long, and every
// screen that shows them is checked for text spilling over an edge or cut mid-letter.
import { expect, test, type Page } from "@playwright/test";
import { findOverflows } from "./overflow";
import { SCREENS } from "./screens";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);

test.beforeAll(async () => {
  const r = await fetch(`${DAEMON}/mock/long-text`, { method: "POST" });
  expect(r.ok).toBe(true);
  const a = await fetch(`${DAEMON}/mock/attribution`, { method: "POST" });
  expect(a.ok).toBe(true);
});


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

for (const width of [1400, 1024]) test(`long text stays inside its box at ${width}px: signing in with a code, and the signed-in devices`, async ({ page }) => {
  await page.setViewportSize({ width, height: 900 });
  const name = "the-workstation-under-the-desk-in-the-second-office-on-the-left".repeat(3);
  const cors = { "access-control-allow-origin": "*" };
  let refuse = true;
  await page.addInitScript(([id, name, address]) => localStorage.setItem("quark.connections", JSON.stringify([{ id, kind: "local", name, custom_name: name, address, last_used: "" }])),
    [`daemon:${DAEMON}`, name, DAEMON]);
  await page.route(`${DAEMON}/v1/health`, async (r) => {
    if (refuse) return r.fulfill({ status: 401, headers: cors, json: { error: { code: "pairing_required", message: "pair it" } } });
    const res = await r.fetch();
    return r.fulfill({ response: res, json: { ...await res.json(), capabilities: { pairing: true } } });
  });
  await page.route(`${DAEMON}/v1/paired-devices`, (r) => r.fulfill({ headers: cors, json: [
    { id: "dev_1", name, kind: "desktop", paired_at: "2026-12-01T00:00:00Z", last_seen_at: "2026-12-01T00:00:00Z", current: false }] }));
  await page.route(`${DAEMON}/v1/paired-devices/codes`, (r) => r.fulfill({ status: 201, headers: cors, json: {
    code: "BCDF-GHJK", expires_at: "2026-12-01T00:10:00Z", address: `https://${name.slice(0, 60)}.tail1.ts.net` } }));
  await open(page, "#/");
  await expect(page.getByTestId("enter-code")).toBeVisible();
  expect(await findOverflows(page)).toEqual([]);
  refuse = false;
  await open(page, `#/connections/${encodeURIComponent(`daemon:${DAEMON}`)}`);
  await page.reload();
  await expect(page.getByTestId("device-dev_1")).toBeVisible();
  expect(await findOverflows(page)).toEqual([]);
  await page.getByTestId("device-add").click();
  await expect(page.getByTestId("device-code-value")).toBeVisible();
  expect(await findOverflows(page)).toEqual([]);
});

for (const width of [1400, 1024]) test(`long text stays inside its box at ${width}px: memory atlas, river and curator`, async ({ page }) => {
  await page.setViewportSize({ width, height: 900 });
  const topic = "iris-gateway-agentic-presign-route-release-and-rollout-to-development";
  await page.request.post(`${DAEMON}/mock/projects/longtext/memory/curated`, { data: {
    memories: [0, 3, 9].map((days) => ({ key: `the-iris-gateway-presign-route-needs-a-bearer-token-${width}-${days}`, value: `${topic} `.repeat(4), topic: `${topic}-${days}`, days })),
    items: [{ action: "expire", keys: [`the-iris-gateway-presign-route-needs-a-bearer-token-${width}-9`], why: `${topic} `.repeat(4) }],
  } });
  await open(page, "#/p/longtext/memory");
  for (const [view, ready] of [["atlas", "atlas-topic"], ["river", "memory-river"], ["curator", "memory-curator"]]) {
    await page.getByTestId(`memory-view-${view}`).click();
    await expect(page.getByTestId(ready).first()).toBeVisible();
    await page.waitForTimeout(300);
    const found = await findOverflows(page);
    await page.screenshot({ path: `test-results/long-text-${width}-memory-${view}.png` });
    expect(found, JSON.stringify(found, null, 1)).toEqual([]);
  }
});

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

test("long text stays inside its box: agent starts with a long name", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  await open(page, "#/t/attr-long-name");
  await page.getByRole("tab", { name: "Why this agent" }).click();
  const starts = page.getByTestId("agent-starts");
  await expect(starts).toBeVisible();
  await expect(starts).toContainText("An extraordinarily long name");
  await expect(starts).toContainText("claude-sonnet-5-5-with-a-long-model-name-for-the-gateway");
  const cut = await starts.evaluate((el) => {
    const name = [...el.querySelectorAll("span")].find((s) => s.textContent!.startsWith("An extraordinarily"))!;
    return name.scrollWidth > name.clientWidth + 1;
  });
  expect(cut).toBe(true);
  expect(await findOverflows(page)).toEqual([]);
  await page.screenshot({ path: "test-results/long-text-agent-starts.png" });
});

for (const width of [390, 1400]) test(`long text stays inside its box at ${width}px: process-only fallback reason`, async ({ page }) => {
  await page.setViewportSize({ width, height: 900 });
  await open(page, "#/t/po-fallback");
  await page.getByRole("tab", { name: "Why this agent" }).click();
  const line = page.getByTestId("why-process-only");
  await expect(line).toBeVisible();
  await expect(line).toContainText("bwrap refused a new PID namespace");
  await page.waitForTimeout(300);
  expect(await findOverflows(page)).toEqual([]);
});

for (const width of [1400, 390]) test(`long text stays inside its box at ${width}px: web search`, async ({ page }) => {
  await page.setViewportSize({ width, height: 900 });
  const long = "A very long provider notice that keeps going and going with details of a Project and its search words and everything else that could be said about it. ".repeat(4);
  await page.route(`${DAEMON}/v1/web-search`, async (r) => {
    const body = await (await fetch(`${DAEMON}/v1/web-search`)).json();
    for (const p of body.providers) { p.notice = long; p.data_use = long; p.name = "Tavily the search provider with a very long name"; }
    await r.fulfill({ headers: { "access-control-allow-origin": "*" }, json: body });
  });
  await open(page, "#/dispatch");
  await page.getByTestId("dispatch-tab-websearch").click();
  await expect(page.getByTestId("web-search")).toBeVisible();
  const found = await findOverflows(page);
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

// A program office and its team, both with long names: the left list, the header's menu, the cards and the Overview.
for (const width of [1400, 1024, 900]) for (const [name, hash, ready] of [["all projects", "#/", "home-office"], ["overview", "#/p/longtext/overview", "overview-waits"]]) {
  test(`long text stays inside its box at ${width}px: program office, ${name}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    const link = { project_id: "longteam", issue_id: "t-1", depends_on_project: "longtext", depends_on_issue: "lt-1", kind: "blocks", created_at: "2026-12-01T00:00:00Z" };
    await page.route((u) => u.origin === DAEMON && ["/v1/projects", "/v1/projects/longteam", "/v1/projects/longteam/links"].includes(u.pathname), async (r) => {
      const { pathname } = new URL(r.request().url());
      const headers = { "access-control-allow-origin": "*" };
      if (pathname.endsWith("/links")) return r.fulfill({ json: [link], headers });
      const all = await (await fetch(`${DAEMON}/v1/projects`)).json() as { id: string; name: string }[];
      const office = all.find((p) => p.id === "longtext")!;
      const team = { ...office, id: "longteam", name: `Team ${office.name}`, parent_id: "longtext" };
      return r.fulfill({ json: pathname === "/v1/projects" ? [...all, team] : team, headers });
    });
    await open(page, hash);
    await expect(page.getByTestId(ready).first()).toBeVisible();
    if (name === "overview") await page.getByTestId("group-switch").click();
    await page.waitForTimeout(300);
    const found = await findOverflows(page);
    await page.screenshot({ path: `test-results/long-text-${width}-office-${name.replace(" ", "-")}.png` });
    expect(found, JSON.stringify(found, null, 1)).toEqual([]);
  });
}

// Quark Cloud's console: one runtime in the fleet, its hosts, projects and workers all with long names.
const LONG = "An extraordinarily long name that a person or an agent wrote without a thought for the width of any box it lands in";
const TOKEN = "ip-10-0-1-12-with-a-very-long-unbroken-machine-name-that-never-ends.us-west-2.compute.internal";
async function openRuntime(page: Page, query = "") {
  const state = (s: string) => ({ state: s, node: TOKEN, since: "2026-12-24T10:00:00Z" });
  const worker = (id: string, s: string, host: string | null) =>
    ({ id, project: `p${id}`, title: `${id} ${LONG}`, harness: "claude-code", state: s, host, parked: false, memory_bytes: 7e9, since: "2026-12-24T10:00:00Z" });
  const sample = { at: "2026-12-24T10:00:00Z", cpu: 0.5, memory_used_bytes: 16e9, memory_total_bytes: 24e9, disk_free_bytes: 6e10 };
  const user = { id: "u1", name: LONG, login: null, avatar_url: null };
  const runtime = {
    id: "dp_1", status: "active", ...state("running"), owner: user, org: { id: "org_1", name: LONG }, version: "2026.12.24.2", last_seen: "2026-12-24T10:00:00Z", wake_error: null,
    core: { cpu: 0.2, memory_used_bytes: 3e9, memory_total_bytes: 6e9 }, memory: { gib: 24, default_gib: 24, max_gib: 64 },
    projects: ["1", "2", "3"].map((n) => ({ id: `p${n}`, name: `${n} ${LONG}`, activity: n === "2" ? "needs_you" : "working", last_active: null, agents: ["claude-code"] })),
    worker_hosts: [
      { name: `w1-${TOKEN}`, id: "h1", ...state("running"), health: "healthy", reason: null, sample },
      { name: "w2", id: "h2", ...state("crashed"), health: "unreachable", reason: `repairing it: ${LONG} ${TOKEN}`, sample },
    ],
    workers: [worker("1", "running", "h1"), worker("2", "needs_decision", "h1"), worker("3", "running", "h2"), { ...worker("1", "queued", null), id: "4" }],
    workers_total: 4, workers_running: 2, reported_at: "2026-12-24T10:00:00Z", at: "2026-12-24T10:00:30Z",
  };
  const answers: Record<string, unknown> = {
    "/v1/auth/web/session": { access_token: "t", expires_in: 900, token_type: "Bearer", user },
    "/v1/me": { user, orgs: [{ id: "org_1", name: LONG, slug: "long", role: "admin" }], deployment_admin: true },
    "/v1/instance/runtimes/dp_1": runtime,
    "/v1/instance/alarms": { alarms: [], repaired: [], alarm_counts: { needs: 0, busy: 0, warn: 0, done: 0 } },
  };
  await page.route((u) => u.port === "1421" && (u.pathname.startsWith("/v1/") || u.pathname.startsWith("/console/")), async (r) => {
    const { pathname } = new URL(r.request().url());
    if (pathname.startsWith("/console/")) return r.fulfill({ response: await r.fetch({ url: "http://127.0.0.1:1421/console.html" }) });
    return pathname in answers ? r.fulfill({ json: answers[pathname] }) : r.fulfill({ status: 404, json: { error: { code: "not_found", message: "not in this test" } } });
  });
  await page.goto(`/console/instance/fleet/dp_1${query}`);
}

for (const width of [1400, 1024]) for (const view of ["map", "tree", "host drawer", "memory dialog"]) {
  test(`long text stays inside its box at ${width}px: console runtime, ${view}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await openRuntime(page, view === "tree" ? "?view=tree" : "");
    await expect(page.getByTestId(view === "tree" ? "runtime-tree" : "runtime-map")).toBeVisible();
    if (view === "host drawer") {
      await page.getByRole("button", { name: "w2", exact: true }).click();
      await expect(page.getByRole("dialog")).toBeVisible();
    }
    if (view === "memory dialog") {
      await page.getByTestId("runtime-memory-change").click();
      await expect(page.getByTestId("runtime-memory-dialog")).toBeVisible();
    }
    await page.waitForTimeout(300);
    const found = await findOverflows(page);
    await page.screenshot({ path: `test-results/long-text-${width}-console-${view.replace(" ", "-")}.png` });
    expect(found, JSON.stringify(found, null, 1)).toEqual([]);
  });
}

for (const width of [1400, 1024]) test(`long text stays inside its box at ${width}px: dock, quick ask and @ briefs`, async ({ page }) => {
  await page.setViewportSize({ width, height: 900 });
  const check = async (name: string) => {
    await page.waitForTimeout(300);
    const found = await findOverflows(page);
    await page.screenshot({ path: `test-results/long-text-${width}-${name}.png` });
    expect(found, `${name}: ${JSON.stringify(found, null, 1)}`).toEqual([]);
  };
  await open(page, "#/p/longtext/decisions/d-long");
  const dock = page.getByTestId("dock");
  await expect(dock.getByTestId("dock-about")).toBeVisible();
  await dock.getByLabel("Ask on the side").fill("What does the release need from me before it can go out to everyone?");
  await check("dock");
  await page.keyboard.press("Control+Shift+K");
  await expect(page.getByTestId("quick-ask-about")).toBeVisible();
  await check("quick-ask");

  await open(page, "#/p/longtext");
  const chat = page.getByTestId("coordinator-chat");
  const box = chat.getByRole("textbox", { name: "Message the coordinator" });
  await box.pressSequentially("@");
  await expect(page.getByTestId("mention-menu").getByRole("option").first()).toBeVisible();
  await check("mentions");
  await box.press("Enter");
  await expect(chat.getByTestId("attached-brief-ask")).toBeVisible();
  await check("attached-brief");
  await chat.getByTestId("attached-brief-remove").click();
});
