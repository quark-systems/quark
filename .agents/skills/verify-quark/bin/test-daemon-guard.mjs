#!/usr/bin/env node
// Proves the verify-quark daemon guard without touching the user's Quark:
// a stand-in "other quarkd" on a random port records every hit, the run's
// daemon is another stand-in, and the app is served by serve.mjs from a
// fixture dist. Fails if a page opened without ?daemon=, or told to use
// the other quarkd, sends anything to the other one, or if a fetch/WebSocket
// to it from the page is not refused.
//
//   node bin/test-daemon-guard.mjs [--no-browser]
import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const here = path.dirname(fileURLToPath(import.meta.url));
const useBrowser = !process.argv.includes("--no-browser");
const appDir = path.resolve(here, "../../../../app");
const requireFromApp = createRequire(path.join(appDir, "package.json"));

const freePort = () => new Promise((res, rej) => {
  const s = net.createServer();
  s.once("error", rej);
  s.listen(0, "127.0.0.1", () => { const p = s.address().port; s.close(() => res(p)); });
});
const hits = [];
// Shape-aware enough for the real app to render its shell: a health object,
// objects for the screens' singletons, arrays for their lists. The guard
// checks above only read `from`, which every answer carries.
const OBJECT_PATHS = new Set(["/v1/setup", "/v1/telemetry", "/v1/update", "/v1/preferences", "/v1/system-health"]);
const standin = (name) => http.createServer((req, res) => {
  hits.push(`${name} ${req.method} ${req.url}`);
  const path = req.url.split("?")[0];
  let body;
  if (path === "/v1/health") body = { status: "ok", version: "0.5.0", engine: "stub", last_seq: 1, api_version: 1, api_min: 1, instance_id: name, features: [], capabilities: {}, from: name };
  else if (OBJECT_PATHS.has(path)) body = { from: name };
  else body = [];
  res.writeHead(200, { "content-type": "application/json" });
  res.end(JSON.stringify(body));
});
const listen = (srv, port) => new Promise((res) => srv.listen(port, "127.0.0.1", res));
const waitHttp = async (url, tries = 50) => {
  for (let i = 0; i < tries; i++) {
    try { const r = await fetch(url); if (r.ok) return; } catch { /* not up yet */ }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`not answering: ${url}`);
};
const get = async (url) => {
  const r = await fetch(url, { redirect: "manual" });
  return { status: r.status, body: await r.text() };
};

let fails = 0;
const check = (name, cond, extra = "") => {
  console.log(`${cond ? "PASS" : "FAIL"} ${name}${extra ? ` (${extra})` : ""}`);
  if (!cond) fails++;
};

const otherPort = await freePort();
const allowedPort = await freePort();
const runPort = await freePort();
const appPort = await freePort();
const other = standin("other");
const allowed = standin("allowed");
const run = standin("run");
await listen(other, otherPort);
await listen(allowed, allowedPort);
await listen(run, runPort);
const otherUrl = `http://127.0.0.1:${otherPort}`;
const allowedUrl = `http://127.0.0.1:${allowedPort}`;
const runUrl = `http://127.0.0.1:${runPort}`;
const appUrl = `http://127.0.0.1:${appPort}`;

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "qv-guard-"));
fs.writeFileSync(path.join(tmp, "index.html"),
  '<!doctype html><html><head><meta charset="utf-8"><title>t</title></head><body><div id="root"></div></body></html>');

const serve = spawn(process.execPath, [path.join(here, "serve.mjs"), "--port", String(appPort),
  "--daemon", runUrl, "--dist", tmp, "--allow", allowedUrl], { stdio: "pipe" });
serve.stderr.on("data", (d) => process.stderr.write(`serve: ${d}`));
try {
  await waitHttp(appUrl);

  // 1. Bare page: guard injected, daemon rewritten to this server's origin.
  const bare = await get(appUrl);
  check("bare page is served", bare.status === 200);
  check("bare page carries the daemon guard", bare.body.includes("quark-verify daemon guard"));
  check("bare page rewrites ?daemon= to its own origin", bare.body.includes('q.set("daemon",location.origin)'));

  // 2. Unallowed ?daemon= (a port that is not --allow'ed): same rewrite,
  //    and the guard's allow list does not name it.
  const unallowedPort = await freePort();
  const told = await get(`${appUrl}/?daemon=http://127.0.0.1:${unallowedPort}/#/new`);
  check("unallowed ?daemon= page carries the guard", told.body.includes("quark-verify daemon guard"));
  check("unallowed ?daemon= is not in the guard allow list", !told.body.includes(`"http://127.0.0.1:${unallowedPort}"`));

  // 3. --allow'ed ?daemon=: named in the allow list.
  const allowedPage = await get(`${appUrl}/?daemon=${allowedUrl}`);
  check("--allow'ed ?daemon= is in the guard allow list", allowedPage.body.includes(`"http://127.0.0.1:${allowedPort}"`));

  // 4. Proxy still reaches the run daemon.
  const proxied = await get(`${appUrl}/v1/health`);
  check("proxy reaches the run daemon", proxied.status === 200 && JSON.parse(proxied.body).from === "run");
  check("nothing reached the other quarkd stand-in yet", !hits.some((h) => h.startsWith("other ")), hits.join("; "));

  if (useBrowser) {
    const { chromium } = requireFromApp("@playwright/test");
    const exec = process.env.PW_CHROMIUM || `${process.env.HOME}/.cache/ms-playwright/chromium-1217/chrome-linux64/chrome`;
    const browser = await chromium.launch({ executablePath: exec, headless: true, args: ["--no-sandbox"] });
    try {
      const page = await browser.newPage();
      // Open bare: no ?daemon=. The app fixture has no bundle, so check the
      // URL the guard rewrote it to and what page code can reach.
      await page.goto(appUrl + "#/new");
      check("bare open rewrites ?daemon= to the app server", page.url() === `${appUrl}/?daemon=${encodeURIComponent(appUrl)}#/new`, page.url());
      const fetchOther = await page.evaluate(async (u) => {
        try { await fetch(u + "/v1/health"); return "reached"; } catch (e) { return String(e.name || e.message); }
      }, otherUrl);
      check("page fetch to another quarkd is refused", fetchOther !== "reached", fetchOther);
      const fetchOtherUrlObj = await page.evaluate(async (u) => {
        try { await fetch(new URL(u + "/v1/health")); return "reached"; } catch (e) { return String(e.name || e.message); }
      }, otherUrl);
      check("page fetch(new URL(...)) to another quarkd is refused", fetchOtherUrlObj !== "reached", fetchOtherUrlObj);
      const fetchOwnUrlObj = await page.evaluate(async (u) => {
        const r = await fetch(new URL(u + "/v1/health")); return r.ok ? (await r.json()).from : "not-ok";
      }, appUrl);
      check("page fetch(new URL(...)) to its own app server works", fetchOwnUrlObj === "run", String(fetchOwnUrlObj));
      const fetchOwn = await page.evaluate(async (u) => {
        const r = await fetch(u + "/v1/health"); return r.ok ? (await r.json()).from : "not-ok";
      }, appUrl);
      check("page fetch to its own app server works", fetchOwn === "run", String(fetchOwn));
      const wsOther = await page.evaluate((u) => new Promise((resolve) => {
        try { const ws = new WebSocket(u.replace(/^http/, "ws") + "/v1/events"); ws.onerror = () => resolve("error"); ws.onopen = () => { ws.close(); resolve("opened"); }; }
        catch (e) { resolve("threw"); }
      }), otherUrl);
      check("page WebSocket to another quarkd is refused", wsOther !== "opened", wsOther);
      const wsOwn = await page.evaluate((u) => {
        try { const ws = new WebSocket(u.replace(/^http/, "ws") + "/v1/events"); ws.onerror = () => {}; return "constructed"; }
        catch (e) { return String(e.name || e.message); }
      }, appUrl);
      check("page WebSocket to its own app server is not blocked (ws scheme normalized)", wsOwn === "constructed", wsOwn);
      // Told to use another quarkd: guard rewrites before any request.
      await page.goto(`${appUrl}/?daemon=${otherUrl}/#/p/x`);
      check("told ?daemon= rewrites to the app server", page.url() === `${appUrl}/?daemon=${encodeURIComponent(appUrl)}#/p/x`, page.url());
    } finally { await browser.close(); }

    // 5. The connection switcher: the same guard, from inside the app. A
    //    second connection (as if added earlier) points at the other
    //    stand-in; switching to it must send nothing there and must say so,
    //    not hang or pretend the daemon did not answer.
    const dist = path.join(appDir, "dist");
    if (!fs.existsSync(path.join(dist, "index.html"))) {
      check("real app build for the switcher test (npm run build in app/)", false, dist);
    } else {
      const appPort2 = await freePort();
      const appUrl2 = `http://127.0.0.1:${appPort2}`;
      const serve2 = spawn(process.execPath, [path.join(here, "serve.mjs"), "--port", String(appPort2),
        "--daemon", runUrl, "--dist", dist], { stdio: "pipe" });
      serve2.stderr.on("data", (d) => process.stderr.write(`serve2: ${d}`));
      try {
        await waitHttp(appUrl2);
        hits.length = 0;
        const browser2 = await chromium.launch({ executablePath: exec, headless: true, args: ["--no-sandbox"] });
        try {
          const page = await browser2.newPage();
          await page.goto(appUrl2 + "#/");
          await page.waitForSelector('[data-testid="connection-switcher"]', { timeout: 15000 });
          await page.evaluate((u) => {
            localStorage.setItem("quark.connections", JSON.stringify(
              [{ id: `daemon:${u}`, kind: "local", name: "", address: u, last_used: "" }]));
          }, otherUrl);
          await page.reload();
          await page.waitForSelector('[data-testid="connection-switcher"]', { timeout: 15000 });
          await page.getByTestId("connection-switcher").click();
          const item = page.getByTestId(`connection-daemon:${otherUrl}`);
          await item.waitFor({ timeout: 10000 });
          check("switcher lists the second connection", true);
          check("opening the switcher sends nothing to the other quarkd", !hits.some((h) => h.startsWith("other ")), hits.join("; "));
          await item.click();
          await page.getByTestId("connection-down").waitFor({ timeout: 15000 });
          const downText = await page.getByTestId("connection-down").innerText();
          check("switching says the run will not use another connection", /won't use another connection/.test(downText), downText.replace(/\n+/g, " ").slice(0, 200));
          check("switching shows the guard refusal, not a dead daemon", /quark-verify: blocked/.test(downText), downText.replace(/\n+/g, " ").slice(0, 200));
          check("switching sends nothing to the other quarkd", !hits.some((h) => h.startsWith("other ")), hits.join("; "));
          // The way back has to work, and the run's daemon has to answer again.
          const runHitsBefore = hits.filter((h) => h.startsWith("run ")).length;
          await page.getByTestId("connection-back").click();
          await page.waitForFunction(() => !document.querySelector('[data-testid="connection-down"]'), null, { timeout: 15000 }).catch(() => {});
          await page.waitForTimeout(2000);
          check("switching back leaves the refusal page", !(await page.getByTestId("connection-down").count()),
            (await page.locator("body").innerText()).replace(/\n+/g, " ").slice(0, 200));
          check("switching back reaches the run's daemon again", hits.filter((h) => h.startsWith("run ")).length > runHitsBefore);
          check("switching back sends nothing to the other quarkd", !hits.some((h) => h.startsWith("other ")), hits.join("; "));
        } finally { await browser2.close(); }
      } finally { serve2.kill(); }
    }
    check("other quarkd stand-in saw no request from the browser", !hits.some((h) => h.startsWith("other ")), hits.join("; "));
  }
} finally {
  serve.kill();
  other.close(); allowed.close(); run.close();
  fs.rmSync(tmp, { recursive: true, force: true });
}
console.log(fails ? `${fails} failure(s)` : "all daemon-guard checks passed");
process.exit(fails ? 1 : 0);
