// Splitting a project into teams (quark#614), with the daemon's answers stubbed: the demo daemon
// keeps no split plans.
import { expect, test, type Page } from "@playwright/test";

const HERE = "http://127.0.0.1:7392"; // the demo daemon
const at = "2026-12-01T00:00:00Z";
const project = (id: string, name: string) => ({ id, name, goal: "", parent_id: null as string | null, status: "ready", repos: [], created_at: at, updated_at: at, archived_at: null as string | null });

async function tempo(page: Page, plan = true) {
  const all = [project("prj_t", "Tempo")];
  const items = [
    { kind: "issue", id: "t-17", title: "Ship the engine API", labels: ["engine"] },
    { kind: "issue", id: "t-41", title: "Batch the lake writer", in_work: true, task_id: "task_41" },
    { kind: "issue", id: "t-52", title: "Move writes to the engine" },
    { kind: "issue", id: "t-60", title: "Announce the beta" },
    { kind: "memory", id: "port", title: "The engine listens on port 7400" },
    { kind: "artifact", id: "art_1", title: "Engine design" },
  ];
  const s = {
    split: plan ? { project_id: "prj_t", revision: 1, state: "proposed", updated_by: "coordinator", updated_at: at, running: false, teams: [] as any[],
      spec: { targets: [
        { name: "Engine", goal: "Serve every read.", repos: ["engine"], labels: ["engine"], memories: ["port"], artifacts: ["engine-design"] },
        { name: "Lake writes", repos: ["lake"], issues: ["t-41", "t-52"] },
      ] } } as any : null,
    saved: [] as any[], undone: [] as any[], asked: [] as string[], stale: false,
  };
  const preview = () => {
    const dirs = s.split.spec.targets.map((t: any) => t.name.toLowerCase().replace(/ /g, "-"));
    const where = items.map((i: any) => {
      const n = s.split.spec.targets.findIndex((t: any) => i.kind === "issue" ? t.issues?.includes(i.id) || t.labels?.some((l: string) => i.labels?.includes(l))
        : i.kind === "memory" ? t.memories?.includes(i.id) : t.artifacts?.some((a: string) => a === i.id || a === "engine-design"));
      return { ...i, ...(n < 0 ? {} : { target: dirs[n] }) };
    });
    const counts = (dir?: string) => {
      const c = (k: string) => where.filter((i: any) => i.target === dir && i.kind === k).length;
      return { issues: c("issue"), open_issues: c("issue"), memories: c("memory"), artifacts: c("artifact"), decisions: 0, open_decisions: 0, memory_proposals: 0, lfs_objects: 0 };
    };
    const to = (id: string) => where.find((i: any) => i.id === id)!.target;
    const links = [["t-52", "t-17"], ["t-60", "t-17"]].filter(([a, b]) => to(a) !== to(b))
      .map(([a, b]) => ({ target: to(a) ?? "", issue: a, depends_on_target: to(b), depends_on: b, kind: "blocks" }));
    return { targets: dirs.map((dir: string, i: number) => ({ name: s.split.spec.targets[i].name, dir, counts: counts(dir) })), left_behind: counts(undefined), items: where, links,
      checks: [
        ...(to("t-41") ? [{ level: "block", code: "issue_in_work", message: "t-41 has a worker on it" }] : []),
        { level: "warn", code: "access_stays", message: "secrets (2) set for this Project stay with it" },
      ] };
  };
  await page.route((u) => u.origin === HERE && (u.pathname.startsWith("/v1/projects") || u.pathname === "/v1/coordinators/prj_t/messages"), async (r) => {
    const url = new URL(r.request().url()), method = r.request().method();
    const json = (body: unknown, status = 200) => r.fulfill({ status, json: body, headers: { "access-control-allow-origin": "*" } });
    if (method === "OPTIONS") return r.fulfill({ status: 204, headers: { "access-control-allow-origin": "*", "access-control-allow-headers": "*", "access-control-allow-methods": "*" } });
    if (url.pathname.startsWith("/v1/coordinators")) {
      if (method !== "POST") return json(s.asked.length ? proposed : []);
      s.asked.push(r.request().postDataJSON().text);
      return json({ message_id: "m1", state: "queued", accepted_at: at }, 202);
    }
    if (url.pathname === "/v1/projects") return json(all);
    const m = url.pathname.match(/^\/v1\/projects\/(prj_[tel])(.*)$/);
    const p = m && all.find((x) => x.id === m[1]);
    if (!m) return r.continue();
    if (!p) return json({ error: { code: "not_found", message: "no project" } }, 404);
    if (m[2] === "") return json(p);
    if (m[2] === "/split" && method === "PUT") {
      const body = r.request().postDataJSON();
      if (s.stale) { s.stale = false; s.split = { ...s.split, revision: 7 }; return json({ error: { code: "conflict", message: "changed" } }, 409); }
      s.saved.push(body); s.split = { ...s.split, spec: body.spec, revision: s.split.revision + 1, updated_by: "you" };
      return json(s.split);
    }
    if (m[2] === "/split" && method === "DELETE") { s.split = null; return r.fulfill({ status: 204, headers: { "access-control-allow-origin": "*" } }); }
    if (m[2] === "/split") return s.split ? json(s.split) : json({ error: { code: "not_found", message: "no plan" } }, 404);
    if (m[2] === "/split/preview") return json(preview());
    if (m[2] === ":split") {
      s.split = { ...s.split, state: "applying", running: true, teams: [{ project_id: "prj_e", name: "Engine" }, { project_id: "prj_l", name: "Lake writes" }] };
      all.push({ ...project("prj_e", "Engine"), parent_id: "prj_t" });
      await new Promise((done) => setTimeout(done, 4000));
      all.push({ ...project("prj_l", "Lake writes"), parent_id: "prj_t" });
      s.split = { ...s.split, state: "applied", running: false };
      return json({ split: s.split, import: { targets: [] } });
    }
    if (m[2] === "/split/undo") return json({ since: [{ project_id: "prj_e", name: "Engine", tasks: 2, issues: 3 }], at_work: [] });
    if (m[2] === ":unsplit") { s.undone.push(r.request().postDataJSON()); s.split = { ...s.split, state: "proposed", teams: [], revision: s.split.revision + 1 }; return json(s.split); }
    return r.continue();
  });
  return s;
}

/** The coordinator's `propose_split` call and Quark's answer to it, as its conversation records them. */
const proposed = [
  { id: 1, role: "user", text: "Split it", is_error: false, truncated: false, ts: at },
  { id: 2, role: "tool_call", text: "{}", tool_name: "mcp__quark-coordinator__propose_split", tool_call_id: "c1", is_error: false, truncated: false, ts: at, tool: { kind: "other", title: "propose_split" } },
  { id: 3, role: "tool_result", tool_call_id: "c1", is_error: false, truncated: false, ts: at, text: `Split plan, revision 1 (last changed by coordinator). Each team takes:
- Engine: 34 issues (20 open), 11 memories, 4 library files
  Repos: engine
- Lake writes: 26 issues (9 open), 9 memories, 2 library files
  Repos: lake
This Project becomes their program office and keeps: 12 issues (3 open), 23 memories, 7 library files

In the way; it cannot be applied yet:
- t-41 has a worker on it` },
  { id: 4, role: "assistant", text: "The plan is ready.", is_error: false, truncated: false, ts: at },
];

const shot = async (page: Page, name: string) => { if (process.env.SHOT) await page.screenshot({ path: `${process.env.SHOT}/${name}.png` }); };

test("a split plan is reviewed, changed, applied and undone", async ({ page }) => {
  const s = await tempo(page);
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto(`/?daemon=${HERE}#/p/prj_t/settings/lifecycle`);
  await expect(page.getByTestId("setting-split")).toContainText("It stays where it runs; moving it is separate.");
  await shot(page, "settings");
  await page.getByTestId("open-split").click();
  await expect(page.getByRole("heading", { name: "Split Tempo into 2 teams" })).toBeVisible();
  await expect(page.getByTestId("split-blocked")).toContainText("t-41 “Batch the lake writer”");
  await expect(page.getByTestId("split-apply")).toBeDisabled();
  await expect(page.getByTestId("split-waits")).toContainText("2 issues will wait on another project's");
  await expect(page.getByTestId("split-team")).toHaveText([/^Engine.*111$/, /^Lake writes.*200$/, /^Tempo.*Program office100$/]);
  await shot(page, "review");

  // An issue taken by a label moves by id.
  await page.getByRole("combobox", { name: "Where t-17 goes" }).click();
  await page.getByRole("option", { name: "Lake writes" }).click();
  await expect(page.getByTestId("split-waits")).toContainText("1 issue will wait");
  expect(s.saved[0]).toMatchObject({ revision: 1, spec: { targets: [{ labels: [], issues: [] }, { issues: ["t-41", "t-52", "t-17"] }] } });
  await page.getByTestId("keep-issue").click();
  await expect(page.getByTestId("split-blocked")).toHaveCount(0);

  await page.getByTestId("split-apply").click();
  await expect(page.getByTestId("split-progress")).toContainText("Splitting Tempo…");
  await expect(page.getByTestId("split-progress").getByRole("listitem")).toHaveText(["EngineSet up", "Lake writesNext"]);
  await shot(page, "progress");
  await expect(page.getByTestId("split-applied")).toContainText("Tempo is now the program office of 2 teams", { timeout: 10000 });
  await shot(page, "applied");
  await page.getByTestId("split-undo").click();
  await expect(page.getByTestId("undo-since")).toContainText("2 tasks and 3 new or changed issues stay in the archived Engine");
  await shot(page, "undo");
  await page.getByRole("button", { name: "Undo and leave that work behind" }).click();
  await expect(page.getByRole("heading", { name: "Split Tempo into 2 teams" })).toBeVisible();
  expect(s.undone).toEqual([{ discard_work: true }]);
});

test("a plan someone changed since is shown again, and can be discarded", async ({ page }) => {
  const s = await tempo(page);
  await page.goto(`/?daemon=${HERE}#/p/prj_t/split`);
  s.stale = true;
  await page.getByTestId("keep-issue").click();
  await expect(page.getByTestId("split-error")).toContainText("The plan changed since you opened it");
  await expect(page.getByTestId("keep-issue")).toBeEnabled();
  expect(s.saved).toEqual([]);
  await page.getByTestId("split-discard").click();
  await page.getByTestId("discard-split-action").click();
  await expect(page.getByTestId("no-split")).toBeVisible();
});

test("a team in the plan is renamed or dropped", async ({ page }) => {
  const s = await tempo(page);
  await page.goto(`/?daemon=${HERE}#/p/prj_t/split`);
  await page.getByTestId("split-team").nth(1).click();
  await page.getByTestId("rename-team").click();
  await page.getByLabel("Team name").fill("engine");
  await expect(page.getByTestId("rename-team-dialog-action")).toBeDisabled();
  await page.getByLabel("Team name").fill("Lakehouse");
  await page.getByTestId("rename-team-dialog-action").click();
  await expect(page.getByTestId("split-items").getByRole("heading")).toHaveText("Lakehouse");
  await shot(page, "rename-drop");
  await page.getByTestId("drop-team").click();
  await expect(page.getByTestId("drop-team-dialog")).toContainText("What it was to take stays in Tempo: 2 issues, 0 memories and 0 library files.");
  await page.getByTestId("drop-team-dialog-action").click();
  await expect(page.getByRole("heading", { name: "Split Tempo into 1 team" })).toBeVisible();
  await expect(page.getByTestId("split-team")).toHaveText([/^Engine.*111$/, /^Tempo.*Program office300$/]);
  expect(s.saved.map((x) => x.spec.targets.map((t: any) => t.name))).toEqual([["Engine", "Lakehouse"], ["Engine"]]);
  await page.getByTestId("split-team").first().click();
  await expect(page.getByTestId("drop-team")).toBeDisabled();
});

test("without a plan, Settings asks the coordinator for one", async ({ page }) => {
  const s = await tempo(page, false);
  await page.goto(`/?daemon=${HERE}#/p/prj_t/settings/lifecycle`);
  await page.getByTestId("plan-split").click();
  await expect(page).toHaveURL(/#\/p\/prj_t$/);
  expect(s.asked[0]).toContain("Plan how to split this project into teams");
  expect(s.asked[0]).toContain("propose_split");
  // The plan it writes is a card in the conversation that opens the review.
  await page.reload();
  const card = page.getByTestId("split-proposed");
  await expect(card).toContainText("Split into Engine and Lake writes");
  await expect(card).toContainText("60 issues, 20 memories and 6 library files go to teams. 1 thing is in the way.");
  await shot(page, "card");
  await card.getByRole("link", { name: "Review the plan" }).click();
  await expect(page).toHaveURL(/#\/p\/prj_t\/split$/);
});
