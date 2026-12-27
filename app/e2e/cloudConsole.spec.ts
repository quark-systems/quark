// The desktop app on a Quark Cluster, signed in to Quark Cloud: the pages that read Quark Cloud
// through the desktop shell's relay (`remote_cloud`, src-tauri/src/remote.rs) load and show
// what it answers. The shell is stubbed; the relay's own path guard is tested in Rust against
// every call in src/cloud.ts (quark-client `every_desktop_cloud_call_is_relayed`).
import { expect, test } from "@playwright/test";

type Call = { method: string; path: string };

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem("quark.remote", JSON.stringify({ control: "https://cloud.quark.example", dataPlane: "dp_1", name: "Matt's runtime" }));
    const calls: { method: string; path: string }[] = [];
    (window as any).__cloudCalls = calls;
    const release = {
      id: "2026.12.21.3", version: "0.5.0-beta.2+160.gdcb9d391731f", commit: "dcb9d391731fb17f53748a3bfe450a2775e0aa7a",
      previous: "2026.12.21.2", deployed_at: "2026-12-21T18:30:00Z", changes: [{ pr: 661, title: "Read a setup-token's Claude quota from rate-limit headers" }],
    };
    const cloud: Record<string, unknown> = {
      "GET /v1/me": { user: { id: "usr_1", name: "Matt", login: "matt" }, orgs: [{ id: "org_1", name: "Apptio", role: "admin" }] },
      "GET /v1/me/agents": {
        ready: true,
        agents: [{ kind: "claude", hint: "…wxyz", since: "2026-12-18T22:00:00Z", method: "subscription", state: "ok", projects: 2,
          quota: { state: "ok", remaining_percent: 60, checked_at: "2026-12-21T18:40:00Z" } }],
      },
      "GET /healthz": { ok: true, version: release.version, release: release.id, build: { version: "0.5.0-beta.2", release: "0.5.0-beta.2", commit: release.commit, commits_after: 160 } },
      "GET /v1/releases?limit=10": { current: release, releases: [release] },
    };
    const answers: Record<string, unknown> = {
      remote_token: { token: "t", address: "http://127.0.0.1:7392", role: "admin", expires_in: 3600 },
      connections_list: [],
    };
    (window as any).__TAURI_INTERNALS__ = {
      invoke: async (cmd: string, args: { method?: string; path?: string }) => {
        if (cmd === "remote_cloud") {
          const key = `${args.method} ${args.path}`;
          calls.push({ method: args.method!, path: args.path! });
          if (key in cloud) return cloud[key];
          throw `${args.path} has no answer in this test`;
        }
        return cmd in answers ? answers[cmd] : null;
      },
      transformCallback: () => 0,
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
    };
  });
});

const calls = (page: import("@playwright/test").Page) => page.evaluate(() => (window as any).__cloudCalls as Call[]);

test("Accounts on a Quark Cluster lists Your agents from Quark Cloud", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  const sockets: string[] = [];
  page.on("websocket", (w) => { if (w.url().includes("/v1/")) sockets.push(w.url()); });
  await page.goto("/?daemon=http://127.0.0.1:7392#/accounts");
  const mine = page.getByTestId("cloud-agents");
  await expect(mine).toBeVisible();
  await expect(mine).not.toContainText("didn't load");
  await expect(mine.getByTestId("my-agent-claude")).toBeVisible();
  expect(await calls(page)).toContainEqual({ method: "GET", path: "/v1/me/agents" });
  // The live updates open without the sign-in token in their address.
  await expect.poll(() => sockets.length).toBeGreaterThan(0);
  expect(sockets.join()).not.toContain("token");
  expect(errors).toEqual([]);
});

test("About on a Quark Cluster shows Quark Cloud's build and releases", async ({ page }) => {
  await page.goto("/?daemon=http://127.0.0.1:7392#/about");
  await expect(page.getByTestId("about-cloud-version")).toHaveText("0.5.0-beta.2");
  await expect(page.getByTestId("about-releases")).toContainText("2026.12.21.3 (running)");
  const seen = await calls(page);
  expect(seen).toContainEqual({ method: "GET", path: "/healthz" });
  expect(seen).toContainEqual({ method: "GET", path: "/v1/releases?limit=10" });
});
