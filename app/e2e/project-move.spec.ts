// Moving a program office and its teams from the desktop app, with the shell's commands and the
// move's answers stubbed: the demo daemon has no groups and no Cluster to send them to.
import { expect, test, type Page } from "@playwright/test";

const HERE = "http://127.0.0.1:7392"; // the demo daemon
const CLOUD = "https://cloud.quark.example";
const acme = { id: `cloud:${CLOUD}|dp_1`, kind: "cloud", name: "Acme", address: "https://acme.quark.example",
  control: CLOUD, cluster: "dp_1", last_used: "2026-12-01T00:00:00Z", state: { signed_in: true, projects: 0 } };
const local = { id: "local", kind: "local", name: "This Mac", address: "http://127.0.0.1:7380", last_used: "" };

const at = "2026-12-01T00:00:00Z";
const project = (id: string, name: string, parent_id: string | null) => ({
  id, name, goal: "", parent_id, status: "ready", repos: [], created_at: at, updated_at: at, archived_at: null,
});
const counts = { issues: 9, open_issues: 4, memories: 3, decisions: 2, open_decisions: 0, memory_proposals: 0, artifacts: 1, lfs_objects: 0 };

/** The desktop shell showing Local, where Tempo is the program office of Engine and Lake writes. */
async function group(page: Page) {
  await page.addInitScript((connections) => {
    localStorage.setItem("quark.connections", JSON.stringify(connections));
    const answers: Record<string, unknown> = {
      connections_list: connections,
      remote_token: { token: "short-lived", address: "https://acme.quark.example", role: "admin", expires_in: 900 },
    };
    (window as any).__TAURI_INTERNALS__ = {
      invoke: async (cmd: string) => answers[cmd] ?? null,
      transformCallback: () => 0,
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
    };
  }, [local, acme]);
  const all = [project("prj_t", "Tempo", null), project("prj_e", "Engine", "prj_t"), project("prj_l", "Lake writes", "prj_t")];
  const moves: any[] = [];
  let linked = true;
  // The demo daemon stands in for Local, plus this group.
  await page.route((u) => u.origin === HERE && u.pathname.startsWith("/v1/projects"), async (r) => {
    const url = new URL(r.request().url());
    const json = (body: unknown, status = 200) => r.fulfill({ status, json: body, headers: { "access-control-allow-origin": "*" } });
    if (r.request().method() === "OPTIONS") {
      return r.fulfill({ status: 204, headers: { "access-control-allow-origin": "*", "access-control-allow-headers": "*", "access-control-allow-methods": "*" } });
    }
    if (url.pathname === "/v1/projects") return json(all);
    const m = url.pathname.match(/^\/v1\/projects\/(prj_[tel])(.*)$/);
    if (m) {
      const p = all.find((x) => x.id === m[1])!;
      if (m[2] === "") return json(p);
      if (m[2] === "/move") return json({ error: { code: "not_found", message: "never moved" } }, 404);
      if (m[2] === "/parent") { p.parent_id = r.request().postDataJSON().parent_id; return json(p); }
      if (m[2] === "/links/outside") { linked = false; return json([]); }
      if (m[2] === "/export") {
        const targets = p === all[0] || p.parent_id ? all.filter((x) => x === all[0] || x.parent_id) : [p];
        return json({ targets: targets.map((x) => ({ name: x.name, project_id: x.id, counts })), checks: !linked ? [] : [
          { level: "block", code: "linked_outside", message: "2 issue links with Selah, which stays here; finish or remove them before moving" },
        ] });
      }
      if (m[2] === ":move") {
        const body = r.request().postDataJSON();
        moves.push([p.id, body]);
        const moved = { project_id: p.id, moved_to: body.to, moved_at: at, generation: 1, group: "prj_t" };
        return json({ import: { targets: all.map((x) => ({ name: x.name, outcome: "imported" })) }, moved });
      }
    }
    return r.continue();
  });
  return moves;
}

test("a team moves with its program office and the other teams, or is taken out first", async ({ page }) => {
  const moves = await group(page);
  await page.goto(`/?daemon=${HERE}#/p/prj_e/settings/lifecycle`);
  await page.getByTestId("move-project").click();
  const wizard = page.getByTestId("move-wizard");
  await expect(wizard).toContainText("Engine is a team in Tempo, so Tempo and all its teams move together.");
  await expect(page.getByTestId("move-teams").getByRole("listitem")).toHaveText([
    /^Tempo \(program office\): 4 open issues/, /^Engine: 4 open issues/, /^Lake writes: /,
  ]);
  await expect(page.getByTestId("move-checks")).toContainText("2 issue links with Selah, which stays here");
  await expect(page.getByTestId("move-confirm")).toBeDisabled();
  if (process.env.SHOT) await wizard.screenshot({ path: `${process.env.SHOT}/team.png` });
  await page.getByTestId("remove-outside-links").click();
  await expect(page.getByTestId("move-checks")).toHaveCount(0);
  await expect(page.getByTestId("move-confirm")).toHaveText("Move 3 projects to Acme");
  await page.getByTestId("move-confirm").click();
  await expect(page.getByTestId("project-moved")).toContainText("with Tempo and all its teams");
  expect(moves).toEqual([["prj_e", { to: "https://acme.quark.example", token: "short-lived", group: true }]]);
});

test("a team taken out of its program office moves alone", async ({ page }) => {
  const moves = await group(page);
  await page.goto(`/?daemon=${HERE}#/p/prj_e/settings/lifecycle`);
  await page.getByTestId("move-project").click();
  await page.getByTestId("leave-group").click();
  await expect(page.getByTestId("move-group")).toHaveCount(0);
  await page.getByTestId("remove-outside-links").click();
  await expect(page.getByTestId("move-confirm")).toHaveText("Move to Acme");
  await page.getByTestId("move-confirm").click();
  await expect(page.getByTestId("project-moved")).toBeVisible();
  expect(moves.map((m) => m[0])).toEqual(["prj_e"]);
});
