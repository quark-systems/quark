// "Open <folder> in <app>" in the project header: the desktop app opens a repository by default,
// lists the repositories A to Z then the whole project, and remembers the pick for each project.
// The Tauri opener is stood in for by `window.__quarkDesktopOpener`, which records each open.
import { expect, test, type Page } from "@playwright/test";
import { findOverflows } from "./overflow";

const DAEMON = "http://127.0.0.1:7392";
const WS = "/Users/matt/.quark/projects/open-in";
const LONG = "prism-iris-gateway-with-a-very-long-repository-name-that-keeps-going";

async function createProject(name: string, repos: { url: string; name?: string }[]) {
  const r = await fetch(`${DAEMON}/v1/projects`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ name, workspace_path: WS, repos, agent_config: repos.length ? { harness: "claude-code" } : undefined }),
  });
  expect(r.ok).toBe(true);
  return (await r.json()) as { id: string };
}

async function openDesktop(page: Page, projectId: string) {
  await page.addInitScript(() => {
    const w = window as unknown as { __quarkOpened: [string, string][]; __quarkDesktopOpener: unknown };
    w.__quarkOpened = [];
    w.__quarkDesktopOpener = {
      availableApps: async () => ["finder", "vscodium"],
      openInApp: async (path: string, app: string) => { w.__quarkOpened.push([path, app]); },
    };
  });
  await page.goto(`/?daemon=${DAEMON}#/p/${projectId}/overview`);
  await expect(page.getByTestId("open-in-primary")).toBeVisible();
}

const opened = (page: Page) => page.evaluate(() => (window as unknown as { __quarkOpened: [string, string][] }).__quarkOpened);

test("opens the first repository A to Z, and remembers a picked folder per project", async ({ page }) => {
  const p = await createProject("Open in folders", [
    { url: "https://github.com/acme/zeta.git" },
    { url: "https://github.com/acme/alpha.git" },
    { url: "https://github.com/acme/beta.git" },
  ]);
  await openDesktop(page, p.id);

  const main = page.getByTestId("open-in-primary");
  await expect(main).toHaveText("Openalphain");
  await main.click();
  await expect.poll(() => opened(page)).toEqual([[`${WS}/repos/alpha`, "vscodium"]]);

  await page.getByTestId("open-in-menu").click();
  const items = page.getByTestId("ui-menu").locator("[data-testid^=open-in-folder-], [data-testid=open-in-whole-project]");
  await expect(items).toHaveText(["alphaDefault", "beta", "zeta", "Whole project"]);
  await page.getByTestId("open-in-whole-project").click();
  await expect.poll(() => opened(page)).toContainEqual([WS, "vscodium"]);
  await expect(main).toHaveText("Openwhole projectin");

  await page.reload();
  await expect(page.getByTestId("open-in-primary")).toHaveText("Openwhole projectin");
});

test("a project without repositories opens the whole project and has no Folder section", async ({ page }) => {
  const p = await createProject("Open in no repos", []);
  await openDesktop(page, p.id);
  await expect(page.getByTestId("open-in-primary")).toHaveText("Openwhole projectin");
  await page.getByTestId("open-in-menu").click();
  await expect(page.getByTestId("ui-menu")).toBeVisible();
  await expect(page.getByTestId("open-in-whole-project")).toHaveCount(0);
});

test("a long repository name is cut short in the header and shown in full on hover", async ({ page }) => {
  const p = await createProject("Open in long name", [{ url: `https://github.com/acme/${LONG}.git` }]);
  await page.setViewportSize({ width: 1024, height: 900 });
  await openDesktop(page, p.id);
  const name = page.getByTestId("open-in-folder");
  await expect(name).toHaveText(LONG);
  const box = await name.boundingBox();
  expect(box!.width).toBeLessThanOrEqual(161);
  await name.hover();
  await expect(name).toHaveAttribute("title", LONG);
  const found = await findOverflows(page);
  expect(found, JSON.stringify(found, null, 1)).toEqual([]);
});

test("the web UI links web VSCodium to the chosen folder", async ({ page, context }) => {
  const p = await createProject("Open in web", [
    { url: "https://github.com/acme/web-b.git" },
    { url: "https://github.com/acme/web-a.git" },
  ]);
  await page.route(`${DAEMON}/v1/health`, async (route) => {
    const res = await route.fetch();
    const body = await res.json();
    await route.fulfill({ response: res, json: { ...body, capabilities: { editor_url_template: "/code/?folder={path}" } } });
  });
  await page.goto(`/?daemon=${DAEMON}#/p/${p.id}/overview`);
  const link = page.getByTestId("open-in-vscode");
  await expect(link).toHaveText("Openweb-ain");
  await expect(link).toHaveAttribute("href", `/code/?folder=${encodeURIComponent(`${WS}/repos/web-a`)}`);

  await page.getByTestId("open-in-menu").click();
  const popup = context.waitForEvent("page");
  await page.getByTestId("open-in-folder-web-b").click();
  expect(new URL((await popup).url()).searchParams.get("folder")).toBe(`${WS}/repos/web-b`);
  await expect(link).toHaveText("Openweb-bin");
  await expect(link).toHaveAttribute("href", `/code/?folder=${encodeURIComponent(`${WS}/repos/web-b`)}`);
});
