// Handing work to another project, merging projects, and renaming or dropping a team (quark#614),
// with the daemon's answers stubbed: the demo daemon keeps no such plans.
import { expect, test, type Page } from "@playwright/test";

const HERE = "http://127.0.0.1:7392"; // the demo daemon
const at = "2026-12-01T00:00:00Z";
const project = (id: string, name: string, more = {}) => ({ id, name, goal: "", parent_id: null as string | null, status: "ready", repos: [] as any[], created_at: at, updated_at: at, archived_at: null as string | null, ...more });

async function quark(page: Page) {
  const all = [project("prj_t", "Tempo", { repos: [{ name: "tempo", url: "git@github.com:acme/tempo.git" }] }), project("prj_h", "Lakehouse"),
    project("prj_w", "Lake writes", { parent_id: "prj_t", repos: [{ name: "lake", url: "git@github.com:acme/lake.git" }] })];
  const items = [
    { kind: "issue", id: "t-52", title: "Move writes to the engine", labels: ["lake"], in_work: true, task_id: "task_52" },
    { kind: "issue", id: "t-54", title: "Compact the lake nightly", labels: ["lake"] },
    { kind: "issue", id: "t-31", title: "Pick a table format", labels: ["lake"], closed: true },
    { kind: "issue", id: "t-60", title: "Announce the beta" },
    { kind: "memory", id: "port", title: "The lake listens on port 7400", arrives_as: "port-from-tempo" },
    { kind: "artifact", id: "art_1", title: "Lake design" },
    { kind: "decision", id: "dec_3", title: "D-3 Which table format do we use?", closed: true },
  ];
  const s = { plans: {} as Record<string, any>, saved: [] as any[], undone: [] as string[], asked: [] as string[], stale: false, hold: null as Promise<void> | null };
  const preview = (t: any) => {
    const takes = (i: any) => t.spec.merge || (i.kind === "issue" ? t.spec.issues?.includes(i.id) || i.labels?.some((l: string) => t.spec.labels?.includes(l))
      : i.kind === "memory" ? t.spec.memories?.includes(i.id) : i.kind === "artifact" ? t.spec.artifacts?.includes(i.id) : t.spec.decisions?.includes(i.id));
    const where = items.map((i) => ({ ...i, in_work: t.spec.merge ? false : i.in_work, ...(takes(i) ? { target: "to" } : {}) }));
    const goes = (id: string) => where.some((i) => i.id === id && "target" in i);
    const counts = { issues: 0, open_issues: 0, memories: 0, artifacts: 0, decisions: 0, open_decisions: 0, memory_proposals: 0, lfs_objects: 0 };
    return { targets: [{ name: "to", dir: "to", counts }], left_behind: counts, items: where,
      links: goes("t-54") && !goes("t-60") ? [{ target: "", issue: "t-60", depends_on_target: "to", depends_on: "t-54", kind: "blocks" }] : [],
      joined: t.spec.merge ? [{ project_id: t.project_id, issue_id: "t-54", depends_on_project: t.spec.to, depends_on_issue: "eng-7" }] : [],
      checks: [
        ...(goes("t-52") && !t.spec.merge ? [{ level: "block", code: "issue_in_work", message: "t-52 has a worker on it" }] : []),
        ...(goes("port") ? [{ level: "warn", code: "memory_renamed", message: "Lakehouse has another memory called port, so this one arrives as port-from-tempo" }] : []),
        ...(t.spec.merge ? [{ level: "warn", code: "settings_stay", message: "instructions, dispatch rules and settings stay in Lake writes, archived; Tempo keeps its own" }] : []),
      ] };
  };
  await page.route((u) => u.origin === HERE && (u.pathname.startsWith("/v1/projects") || /^\/v1\/coordinators\/prj_.\/messages$/.test(u.pathname)), async (r) => {
    const url = new URL(r.request().url()), method = r.request().method();
    const json = (body: unknown, status = 200) => r.fulfill({ status, json: body, headers: { "access-control-allow-origin": "*" } });
    if (method === "OPTIONS") return r.fulfill({ status: 204, headers: { "access-control-allow-origin": "*", "access-control-allow-headers": "*", "access-control-allow-methods": "*" } });
    if (url.pathname.startsWith("/v1/coordinators")) {
      if (method !== "POST") return json(s.asked.length ? proposed : []);
      s.asked.push(r.request().postDataJSON().text);
      return json({ message_id: "m1", state: "queued", accepted_at: at }, 202);
    }
    if (url.pathname === "/v1/projects") return json(all);
    const m = url.pathname.match(/^\/v1\/projects\/(prj_[a-z])(.*)$/);
    const p = m && all.find((x) => x.id === m[1]);
    if (!m || !p) return r.continue();
    const plan = s.plans[p.id];
    if (m[2] === "" && method === "PATCH") { Object.assign(p, r.request().postDataJSON()); return json(p); }
    if (m[2] === "") return json(p);
    if (m[2] === "/parent") { p.parent_id = r.request().postDataJSON().parent_id; return json(p); }
    if (m[2] === "/transfer" && method === "PUT") {
      const body = r.request().postDataJSON();
      if (s.stale) { s.stale = false; s.plans[p.id] = { ...plan, revision: 7 }; return json({ error: { code: "conflict", message: "changed" } }, 409); }
      s.saved.push(body);
      return json(s.plans[p.id] = { project_id: p.id, revision: body.revision + 1, state: "proposed", spec: body.spec, updated_by: "you", updated_at: at });
    }
    if (m[2] === "/transfer" && method === "DELETE") { delete s.plans[p.id]; return r.fulfill({ status: 204, headers: { "access-control-allow-origin": "*" } }); }
    if (m[2] === "/transfer") return plan ? json(plan) : json({ error: { code: "not_found", message: "no plan" } }, 404);
    if (m[2] === "/transfer/preview") { const answer = preview(plan), hold = s.hold; s.hold = null; await hold; return json(answer); }
    if (m[2] === ":transfer") {
      s.plans[p.id] = { ...plan, state: "applying", running: true };
      await new Promise((done) => setTimeout(done, 1000));
      if (plan.spec.merge) p.archived_at = at;
      return json(s.plans[p.id] = { ...plan, state: "applied" });
    }
    if (m[2] === "/transfer/undo") return json({ blocked: [], changed: ["t-54 Compact", "t-60 Announce"], repos_stay: plan.spec.merge ? ["lake"] : [] });
    if (m[2] === ":untransfer") { s.undone.push(p.id); p.archived_at = null; return json(s.plans[p.id] = { ...plan, state: "proposed", revision: plan.revision + 1 }); }
    return r.continue();
  });
  return s;
}

const written = { project_id: "prj_t", revision: 1, state: "proposed", updated_by: "coordinator", updated_at: at,
  spec: { to: "prj_h", labels: ["lake"], memories: ["port"], artifacts: ["art_1"], decisions: ["dec_3"] } };

/** The coordinator's `propose_transfer` call and Quark's answer to it, as its conversation records them. */
const proposed = [
  { id: 1, role: "user", text: "Hand it over", is_error: false, truncated: false, ts: at },
  { id: 2, role: "tool_call", text: "{}", tool_name: "mcp__quark-coordinator__propose_transfer", tool_call_id: "c1", is_error: false, truncated: false, ts: at, tool: { kind: "other", title: "propose_transfer" } },
  { id: 3, role: "tool_result", tool_call_id: "c1", is_error: false, truncated: false, ts: at, text: "Hand over to Lakehouse, revision 1 (last changed by coordinator). Lakehouse takes 3 issues (2 open), 1 memories, 1 library files and a copy of 1 decisions.\n\nNothing has changed yet. Only the user can apply the plan." },
  { id: 4, role: "assistant", text: "The plan is ready.", is_error: false, truncated: false, ts: at },
];

const shot = async (page: Page, name: string) => { if (process.env.SHOT) await page.screenshot({ path: `${process.env.SHOT}/${name}.png` }); };

test("work is handed over from Settings through the coordinator, reviewed, and taken back", async ({ page }) => {
  const s = await quark(page);
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto(`/?daemon=${HERE}#/p/prj_t/settings/lifecycle`);
  await page.getByTestId("plan-transfer").click();
  await page.getByRole("combobox", { name: "Hand it to" }).click();
  await page.getByRole("option", { name: "Lakehouse" }).click();
  await page.getByLabel("What should go? (optional)").fill("everything labelled lake");
  await shot(page, "transfer-ask");
  await page.getByTestId("plan-transfer-dialog-action").click();
  await expect(page).toHaveURL(/#\/p\/prj_t$/);
  expect(s.asked[0]).toContain("Plan what to hand over to the project Lakehouse (prj_h)");
  expect(s.asked[0]).toContain("everything labelled lake");
  expect(s.asked[0]).toContain("propose_transfer");
  s.plans.prj_t = written;
  await page.reload();
  const card = page.getByTestId("transfer-proposed");
  await expect(card).toContainText("Hand work to Lakehouse");
  await expect(card).toContainText("3 issues, 1 memory, 1 library file and 1 decision. Nothing is in the way.");
  await card.getByRole("link", { name: "Review the plan" }).click();

  await expect(page.getByRole("heading", { name: "Hand work from Tempo to Lakehouse" })).toBeVisible();
  await expect(page.getByTestId("transfer-item")).toHaveCount(6);
  await expect(page.getByTestId("transfer-waits")).toContainText("t-60 Announce the beta (Tempo) waits for t-54");
  await expect(page.getByTestId("transfer-renamed")).toContainText("arrives as port-from-tempo");
  await expect(page.getByTestId("transfer-apply")).toBeDisabled();
  await shot(page, "transfer-review");
  // One that has a worker stays here: the label becomes the other issues by id.
  await page.getByTestId("transfer-keep-held").click();
  await expect(page.getByTestId("transfer-item")).toHaveCount(5);
  expect(s.saved[0]).toMatchObject({ revision: 1, spec: { to: "prj_h", labels: [], issues: ["t-54", "t-31"] } });
  await page.getByRole("button", { name: "Hand over 5 things" }).click();
  await expect(page.getByTestId("transfer-progress")).toContainText("Handing work to Lakehouse…");
  await expect(page.getByTestId("transfer-applied")).toContainText("Lakehouse has the work from Tempo");
  await page.getByTestId("transfer-undo").click();
  await expect(page.getByTestId("undo-transfer")).toContainText("comes back too: 2 issues changed.");
  await page.getByTestId("undo-transfer-action").click();
  await expect(page.getByTestId("transfer-items")).toBeVisible();
  expect(s.undone).toEqual(["prj_t"]);
});

test("a plan someone changed since is shown again, and can be discarded", async ({ page }) => {
  const s = await quark(page);
  s.plans.prj_t = written;
  await page.goto(`/?daemon=${HERE}#/p/prj_t/transfer`);
  await expect(page.getByTestId("transfer-item").first()).toBeVisible();
  s.stale = true;
  await page.getByTestId("transfer-keep").first().click();
  await expect(page.getByTestId("transfer-error")).toContainText("The plan changed since you opened it");
  expect(s.saved).toEqual([]);
  await page.getByTestId("transfer-discard").click();
  await page.getByTestId("discard-transfer-action").click();
  await expect(page.getByTestId("no-transfer")).toBeVisible();
});

test("a slow answer for an older plan does not replace a newer one", async ({ page }) => {
  const s = await quark(page);
  let answer = () => {};
  s.hold = new Promise<void>((done) => { answer = done; });
  s.plans.prj_t = written;
  const first = page.waitForRequest((r) => r.url().endsWith("/transfer/preview") && r.method() === "GET");
  await page.goto(`/?daemon=${HERE}#/p/prj_t/transfer`);
  const held = await first;
  await expect.poll(() => s.hold === null).toBe(true); // answered with the older plan, and held
  s.plans.prj_t = { ...written, revision: 2, spec: { to: "prj_h", issues: ["t-60"] } };
  await expect(page.getByTestId("transfer-item")).toHaveCount(1);
  answer();
  await (await held.response())!.finished();
  await page.evaluate(() => new Promise((done) => setTimeout(done, 200)));
  await expect(page.getByTestId("transfer-item")).toHaveCount(1);
  await expect(page.getByRole("button", { name: "Hand over 1 thing" })).toBeEnabled();
});

test("a team is renamed from its program office, then dropped by merging it back", async ({ page }) => {
  const s = await quark(page);
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto(`/?daemon=${HERE}#/p/prj_t/overview`);
  await page.getByTestId("team-menu").click();
  await shot(page, "team-menu");
  await page.getByTestId("team-rename").click();
  await page.getByLabel("Team name").fill("Lake writers");
  await page.getByTestId("team-rename-dialog-action").click();
  await expect(page.getByTestId("overview-team")).toContainText("Lake writers");
  await page.getByTestId("team-menu").click();
  await page.getByTestId("team-drop").click();
  await expect(page.getByTestId("team-drop-dialog")).toContainText("Merge it into Tempo");
  await shot(page, "team-drop");
  await page.getByTestId("team-drop-dialog-action").click();
  await expect(page).toHaveURL(/#\/p\/prj_w\/transfer$/);
  expect(s.saved).toEqual([{ spec: { to: "prj_t", merge: true }, revision: 0 }]);
  await expect(page.getByRole("heading", { name: "Merge Lake writers into Tempo" })).toBeVisible();
  await expect(page.getByTestId("merge-total")).toHaveText(["4Issues3 open, 1 closed", /^1Memory/, /^1Library file/, /^1Decision/, "1Repo addedlake"]);
  await expect(page.getByTestId("transfer-joined")).toContainText("t-54 Compact the lake nightly (Lake writers) waits for eng-7");
  await shot(page, "merge-review");
  await page.getByTestId("transfer-apply").click();
  await expect(page.getByTestId("transfer-applied")).toContainText("Lake writers is part of Tempo now");
  await page.getByTestId("transfer-undo").click();
  await expect(page.getByTestId("undo-transfer")).toContainText("Tempo keeps the repo lake.");
  await shot(page, "merge-undo");
  await page.getByTestId("undo-transfer-action").click();
  await expect(page.getByTestId("merge-totals")).toBeVisible();
});

test("a dropped team can become a project of its own", async ({ page }) => {
  await quark(page);
  await page.goto(`/?daemon=${HERE}#/p/prj_t/overview`);
  await page.getByTestId("team-menu").click();
  await page.getByTestId("team-drop").click();
  await page.getByRole("radio", { name: /Make it its own project/ }).click();
  await page.getByTestId("team-drop-dialog-action").click();
  await expect(page.getByTestId("overview-teams")).toHaveCount(0);
});
