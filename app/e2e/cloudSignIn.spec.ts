// Signing in to Quark Cloud from the desktop app's Quark Cloud panel, with the desktop
// shell's commands stubbed: the app must stay up and offer to move Local projects.
import { expect, test } from "@playwright/test";

test("Quark Cloud sign-in: the app stays up and offers to move Local projects", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.addInitScript(() => {
    localStorage.removeItem("quark.moveOffer.dismissed");
    const answers: Record<string, unknown> = {
      remote_sign_in: { user: { login: "matt", name: "Matt" }, orgs: [] },
      remote_data_planes: [{
        org: { id: "org_1", name: "Apptio", role: "admin" },
        data_plane: { id: "dp_1", name: "Matt's runtime", region: "us-west-2", status: "active", address: "https://cloud.quark.example/dp/dp_1" },
      }],
      remote_org_github: { ready: true, installation: { id: 1, account: "quark-systems" }, linkable: [] },
      connections_list: [],
    };
    (window as any).__TAURI_INTERNALS__ = {
      invoke: async (cmd: string) => (cmd in answers ? answers[cmd] : null),
      transformCallback: () => 0,
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
    };
  });
  await page.goto("/?daemon=http://127.0.0.1:7392#/");
  await expect(page.getByTestId("connection")).toContainText("connected");

  await page.getByTestId("connection-switcher").click();
  await page.getByTestId("connection-open-cloud").click();
  const panel = page.getByTestId("remote-panel");
  await panel.getByRole("textbox", { name: "Quark Cloud address" }).fill("https://cloud.quark.example");
  await panel.getByRole("button", { name: "Sign in", exact: true }).click();

  await expect(panel).toContainText("Signed in as matt");
  await expect(panel.getByTestId("move-offer")).toBeVisible();
  await expect(panel.getByTestId("connect-Matt's runtime")).toBeEnabled();
  await expect(page.getByTestId("connection-switcher")).toBeVisible();
  expect(errors).toEqual([]);
});
