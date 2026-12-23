// How a program office and its teams show together (quark#614): the left list, the project header's
// menu, All projects, the Overview and quick search, with the daemon's projects stubbed.
import { expect, test, type Page } from "@playwright/test";

const HERE = "http://127.0.0.1:7392"; // the demo daemon
const at = "2026-12-01T00:00:00Z";
const project = (id: string, name: string, goal = "", parent_id: string | null = null) =>
  ({ id, name, goal, parent_id, status: "ready", repos: [], created_at: at, updated_at: at, archived_at: null });
const ALL = [
  project("prj_o", "Tempo", "One data plane for every cost and usage signal."),
  project("prj_e", "Engine", "Serve every read from one engine.", "prj_o"),
  project("prj_l", "Lake Writes", "Land every record in the lake once.", "prj_o"),
  project("prj_a", "Agentic Work", "Classify the work agents do.", "prj_o"),
  project("prj_s", "Selah", "A Bible lifestream."),
];
const link = (project_id: string, issue_id: string, depends_on_project: string, depends_on_issue: string, resolved_at: string | null = null) =>
  ({ project_id, issue_id, depends_on_project, depends_on_issue, kind: "blocks", created_at: at, resolved_at });
const LINKS = [link("prj_l", "l-1", "prj_e", "e-1"), link("prj_l", "l-1", "prj_e", "e-2"), link("prj_l", "l-2", "prj_e", "e-1"), link("prj_a", "a-1", "prj_l", "l-9", at)];
const DECISION = { id: "dec_l", project_id: "prj_l", question: "Keep the old writer until March?", state: "open", opened_at: at, options: [] };

async function group(page: Page) {
  await page.route((u) => u.origin === HERE && /^\/v1\/(projects|decisions|collections)/.test(u.pathname), async (r) => {
    const { pathname } = new URL(r.request().url());
    const json = (body: unknown, status = 200) => r.fulfill({ status, json: body, headers: { "access-control-allow-origin": "*" } });
    if (r.request().method() !== "GET") return r.continue();
    if (pathname === "/v1/projects") return json(ALL);
    if (pathname === "/v1/decisions") return json([DECISION]);
    if (pathname === "/v1/collections") return json([]);
    const m = pathname.match(/^\/v1\/projects\/(prj_[a-z])(.*)$/);
    if (!m) return r.continue();
    if (m[2] === "") return json(ALL.find((p) => p.id === m[1]));
    if (m[2] === "/links") return json(LINKS.filter((l) => l.project_id === m[1] || l.depends_on_project === m[1]));
    return json({ error: { code: "not_found", message: "not in this demo" } }, 404);
  });
}
const open = (page: Page, hash: string) => page.goto("/?daemon=" + HERE + hash);

test("left list: teams sit under their program office, and fold away without hiding what waits on you", async ({ page }) => {
  await group(page);
  await open(page, "#/");
  const list = page.getByRole("navigation", { name: "Projects" });
  const office = list.getByRole("region", { name: "Tempo", exact: true });
  await expect(office.getByTestId("ll-coordinator").first()).toContainText("Program office");
  const teams = office.getByTestId("ll-teams");
  await expect(teams.getByTestId("ll-coordinator")).toHaveCount(3);
  await expect(teams.getByLabel("1 waiting on you")).toBeVisible();
  await expect(teams).not.toContainText("Selah");

  await office.getByRole("button", { name: "Tempo's teams" }).click();
  await expect(teams).toHaveCount(0);
  await expect(office.getByLabel("1 waiting on you")).toBeVisible();
  await page.reload();
  await expect(office.getByRole("button", { name: "Tempo's teams" })).toHaveAttribute("aria-expanded", "false");
});

test("project header: says office or team, and moves between them on the same tab", async ({ page }) => {
  await group(page);
  await open(page, "#/p/prj_l/overview");
  await expect(page.getByTestId("group-role")).toHaveText("Team of Tempo");
  await page.getByTestId("group-switch").click();
  await expect(page.getByTestId("ui-menu").getByRole("menuitemradio")).toHaveText([/Tempo/, /Agentic Work/, /Engine/, /Lake Writes.*1 to decide/]);
  await page.getByTestId("group-switch-prj_o").click();
  await expect(page).toHaveURL(/#\/p\/prj_o\/overview$/);
  await expect(page.getByTestId("group-role")).toHaveText("Program office · 3 teams");

  await open(page, "#/p/prj_s/overview");
  await expect(page.getByTestId("project-title")).toBeVisible();
  await expect(page.getByTestId("group-switch")).toHaveCount(0);
});

test("overview: which teams wait for which, counting each open issue once", async ({ page }) => {
  await group(page);
  await open(page, "#/p/prj_o/overview");
  const row = (name: string) => page.getByTestId("overview-team").filter({ has: page.getByTestId("team-menu").and(page.getByLabel(`Actions for ${name}`)) });
  await expect(row("Lake Writes").getByTestId("overview-waits")).toHaveText("Waits for Engine (2)");
  await expect(row("Engine").getByTestId("overview-waits")).toHaveText("Holds up Lake Writes (2)");
  await expect(row("Agentic Work").getByTestId("overview-waits")).toHaveCount(0);
  await page.clock.install();
  await open(page, "#/p/prj_l/overview");
  await expect(page.getByTestId("overview-office")).toContainText("Waits for Engine (2)");
  // A blocker that closes while the Overview is open leaves the line by itself.
  await page.route(`${HERE}/v1/projects/prj_l/links`, (r) => r.fulfill({ json: LINKS.slice(2, 3), headers: { "access-control-allow-origin": "*" } }));
  await page.clock.runFor(31_000);
  await expect(page.getByTestId("overview-office")).toContainText("Waits for Engine (1)");
});

test("all projects and quick search group a program office with its teams", async ({ page }) => {
  await group(page);
  await open(page, "#/");
  const office = page.getByTestId("home-office");
  await expect(office.getByTestId("project-card")).toHaveCount(4);
  await expect(office.getByTestId("project-card").first()).toContainText("Program office · 3 teams");
  await expect(page.getByTestId("project-card")).toHaveCount(5);
  await page.keyboard.press("Control+p");
  await page.getByPlaceholder(/Jump to/).fill("project tempo");
  await expect(page.getByRole("option", { name: /Engine.*Team of Tempo/ })).toBeVisible();
});
