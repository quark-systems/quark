import { expect, test, type Page } from "@playwright/test";

// Where a Quark keeps secrets, as Settings › Connections and Accounts say it.
const secret = (id: string, env: string, over: object) => ({
  id, name: env, env, hosts: [], header: "", prefix: "", mode: "value", hint: "x9Qa", since: "2026-12-21T00:00:00Z", last_used: null, ...over,
});
const rules = { allowed: true, value_mode: true, hosts: null, blocked: [] };

async function show(page: Page, secrets: object[], storage: object) {
  await page.route("**/v1/projects/*/secrets", (route) => route.fulfill({ json: { secrets, rules, where: "local", storage } }));
  await page.goto("/?daemon=http://127.0.0.1:7392#/p/quark/settings/connections");
  const box = page.getByTestId("project-secrets");
  await expect(box).toBeVisible();
  return box;
}
const shot = async (page: Page, name: string) => {
  if (process.env.SHOTS) await page.getByTestId("project-secrets").screenshot({ path: `${process.env.SHOTS}/${name}.png` });
};

test("secrets on Linux: each one says which store has it, and where a new one goes", async ({ page }) => {
  const box = await show(page, [
    secret("sec_1", "HF_TOKEN", { kept_in: "keyring" }),
    secret("sec_2", "NPM_TOKEN", { kept_in: "file", old_copy: true }),
  ], { place: "file", keyring: "locked", file: "/home/q/.quark/secrets/secrets.json", in_keyring: 1, old_copies: 1, problem: "one secret is in the system keyring, which is locked. Unlock it by signing in to this machine's desktop" });
  await expect(box).toContainText("kept in the system keyring on Quark's machine");
  await expect(box).toContainText("kept in a sealed file on Quark's machine");
  await expect(box.getByTestId("secrets-problem")).toContainText("which is locked");
  await expect(box.getByTestId("secrets-old-copies")).toContainText("One replaced or removed value may still be in the system keyring");
  await shot(page, "secrets-locked");
  await box.getByRole("button", { name: "Add a secret" }).first().click();
  await expect(page.getByRole("dialog")).toContainText("a sealed file on Quark's machine");
  await expect(page.getByRole("dialog")).not.toContainText("Keychain");
});

test("a secret with no recorded use does not claim it was never used, and a recorded one says when", async ({ page }) => {
  const box = await show(page, [
    secret("sec_1", "HF_TOKEN", { kept_in: "keyring", last_used: null }),
    secret("sec_2", "NPM_TOKEN", { kept_in: "file", last_used: new Date(Date.now() - 12 * 60000).toISOString() }),
  ], { place: "file" });
  await expect(box).toContainText("No use recorded yet");
  await expect(box).not.toContainText("not used yet");
  await expect(box).toContainText("used 12 min ago");
});

test("secrets turned off: the project says why and offers no form", async ({ page }) => {
  const box = await show(page, [], { place: null, off: "hosted_unchecked" });
  await expect(box.getByTestId("secrets-off")).toContainText("This Quark doesn't store secrets. Nothing checks who opens it");
  await expect(box.getByRole("button", { name: "Add a secret" })).toHaveCount(0);
  await shot(page, "secrets-off");
});

test("secrets turned off: Accounts says why there is no key or token to add", async ({ page }) => {
  await page.route("**/v1/health", async (route) => {
    const response = await route.fetch();
    const h = await response.json();
    await route.fulfill({ response, json: { ...h, capabilities: { ...h.capabilities, keychain: false, secrets: "none", secrets_off: "disabled" } } });
  });
  await page.goto("/?daemon=http://127.0.0.1:7392#/accounts");
  await expect(page.getByTestId("accounts-secrets-off")).toContainText("Whoever runs it turned that off");
  await expect(page.getByTestId("set-key")).toHaveCount(0);
  await expect(page.getByTestId("sign-in-with-token")).toHaveCount(0);
});

test("on a Cluster a new secret is an environment variable by default, with the edge as the safer choice and no list of services", async ({ page }) => {
  await page.route("**/v1/projects/*/secrets", (route) => route.fulfill({ json: { secrets: [], rules, where: "cloud" } }));
  await page.goto("/?daemon=http://127.0.0.1:7392#/p/quark/settings/connections");
  const box = page.getByTestId("project-secrets");
  await box.getByRole("button", { name: "Add a secret" }).first().click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("radio", { name: /Environment variable/ })).toBeChecked();
  await expect(dialog).toContainText("Added at the edge (safer)");
  await expect(dialog).not.toContainText("Hugging Face");
  await expect(dialog).not.toContainText("Start from");
  await expect(dialog).toContainText("The agent can read this value.");
  await dialog.getByText("Added at the edge (safer)").click();
  await expect(dialog).toContainText("Allowed hosts");
});
