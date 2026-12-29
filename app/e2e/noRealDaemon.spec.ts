import { createHash } from "node:crypto";
import http from "node:http";
import { chromium, expect, test } from "@playwright/test";
import { refuse } from "./isolation";

// The browser maps 127.0.0.1:7380 to a closed port (playwright.config.ts),
// so a page can never reach a real Quark on the developer's machine, even
// though "This computer" at that address is always in the connection list.
// This proves the mapping, not just that 7380 happens to be closed: the
// test's own server counts what arrives, with and without the rule.
test("the browser's 7380 mapping keeps a page from a loopback server", async () => {
  let requests = 0;
  let upgrades = 0;
  const server = http.createServer((_req, res) => {
    requests++;
    res.setHeader("access-control-allow-origin", "*");
    res.end("ok");
  });
  server.on("upgrade", (req, socket) => {
    upgrades++;
    const accept = createHash("sha1").update(`${req.headers["sec-websocket-key"]}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest("base64");
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as { port: number }).port;
  const base = `http://127.0.0.1:${port}`;
  const launchOptions = test.info().project.use.launchOptions ?? {};
  const { args: _projectArgs, ...rest } = launchOptions as Record<string, unknown>;

  const probe = async (withRule: boolean) => {
    const browser = await chromium.launch({
      ...(rest as { executablePath?: string }),
      args: withRule ? [`--host-resolver-rules=${refuse(port)}`] : [],
    });
    try {
      const page = await browser.newPage();
      const fetched = await page.evaluate(async (url: string) => {
        try {
          const r = await fetch(url);
          return `ok ${r.status}`;
        } catch {
          return "refused";
        }
      }, `${base}/v1/health`);
      const opened = await page.evaluate((url: string) => new Promise<string>((resolve) => {
        const ws = new WebSocket(url);
        ws.onerror = () => resolve("refused");
        ws.onopen = () => { ws.close(); resolve("connected"); };
        setTimeout(() => resolve("timeout"), 3000);
      }), `ws://127.0.0.1:${port}/v1/events`);
      return { fetched, opened };
    } finally {
      await browser.close();
    }
  };

  try {
    const before = { requests, upgrades };
    expect(await probe(true)).toEqual({ fetched: "refused", opened: "refused" });
    expect({ requests, upgrades }).toEqual(before);

    expect(await probe(false)).toEqual({ fetched: "ok 200", opened: "connected" });
    expect(requests).toBe(before.requests + 1);
    expect(upgrades).toBe(before.upgrades + 1);

    // The project's own launch options carry the rule for 7380.
    expect((launchOptions.args ?? []).join(" ")).toContain(refuse(7380));
  } finally {
    server.close();
  }
});
