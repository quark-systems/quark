#!/usr/bin/env node
// Serves the built desktop app (app/dist) and proxies /v1 (HTTP and the
// /v1/events WebSocket) to a daemon, all on one origin, so the app can talk
// to a quarkd on any port without quarkd's CORS list naming it.
//
//   node serve.mjs --port 24201 --daemon http://127.0.0.1:24200 --dist app/dist
//                  [--allow http://127.0.0.1:24299]...
//
// Daemon guard: a page served here must talk to this run's daemon, never to
// another quarkd. Without it, a page opened with no `?daemon=` falls back to
// the app's built-in http://127.0.0.1:7380 (or a daemon saved in the
// viewer's storage), i.e. the person's own Quark. So index.html is served
// with a guard injected before the app's scripts:
//   * a missing or unallowed `?daemon=` is rewritten to this server's own
//     origin (the proxy), preserving the hash, before the app reads it;
//   * fetch, XMLHttpRequest and WebSocket are wrapped to refuse any
//     absolute URL whose origin is not this server's or a `--allow` one
//     (relative URLs, which hit the proxy, always pass).
// `--allow` is the only way another quarkd can be used: `quark-verify launch
// --allow-daemon <url>` records it for the run and passes it here, so an
// explicit ask at launch is what opens the door, not a URL typed later.
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import path from "node:path";

const args = process.argv.slice(2);
const arg = (name) => {
  const i = args.indexOf(name);
  if (i < 0 || !args[i + 1]) throw new Error(`serve.mjs: ${name} is required`);
  return args[i + 1];
};
const allArgs = (name) => {
  const out = [];
  for (let i = 0; i < args.length; i++) if (args[i] === name && args[i + 1]) out.push(args[++i]);
  return out;
};
const port = Number(arg("--port"));
const daemon = new URL(arg("--daemon"));
const dist = path.resolve(arg("--dist"));
const allowed = new Set([`http://127.0.0.1:${port}`]);
for (const u of allArgs("--allow")) {
  try { allowed.add(new URL(u).origin); }
  catch { throw new Error(`serve.mjs: --allow ${u} is not a URL`); }
}
const types = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml",
  ".png": "image/png", ".json": "application/json", ".woff2": "font/woff2", ".wasm": "application/wasm" };

// Guard script, served only inside index.html. `allowed` is this server's
// origin plus the run's `--allow` origins; the page itself is always allowed.
function guardScript() {
  const allowedJson = JSON.stringify([...allowed]);
  return `<script>/* quark-verify daemon guard: this run's daemon only */
(()=>{const ALLOWED=new Set(${allowedJson});ALLOWED.add(location.origin);
const isAbs=u=>/^[a-z][a-z0-9+.-]*:\\/\\//i.test(u);
// WebSocket URLs use ws:/wss: for the same host and port as the http(s)
// origin the allow list holds, so normalize the scheme before checking.
const ok=u=>{try{if(!isAbs(u))return true;const n=new URL(u);n.protocol=n.protocol==="ws:"?"http:":n.protocol==="wss:"?"https:":n.protocol;return ALLOWED.has(n.origin);}catch{return false;}};
const blocked=u=>{const e=new Error("quark-verify: blocked a request to "+u+" (not this run's daemon; relaunch with --allow-daemon to use it)");e.name="QuarkVerifyBlocked";return e;};
try{const q=new URLSearchParams(location.search);const d=q.get("daemon");
if(!d||!ALLOWED.has(new URL(d).origin)){q.set("daemon",location.origin);history.replaceState(null,"",location.pathname+"?"+q+location.hash);}}catch{}
const origFetch=window.fetch.bind(window);
window.fetch=(u,o)=>{const url=typeof u==="string"?u:(u&&u.url)||String(u);if(url&&!ok(url))return Promise.reject(blocked(url));return origFetch(u,o);};
const origOpen=XMLHttpRequest.prototype.open;
XMLHttpRequest.prototype.open=function(m,u){if(u&&!ok(u))throw blocked(u);return origOpen.apply(this,arguments);};
const OrigWS=window.WebSocket;
window.WebSocket=class extends OrigWS{constructor(u,p){if(!ok(u))throw blocked(u);super(u,p);}};
})();<\/script>`;
}

const server = http.createServer((req, res) => {
  if (req.url.startsWith("/v1/") || req.url === "/v1") {
    const up = http.request({ host: daemon.hostname, port: daemon.port, method: req.method, path: req.url,
      headers: { ...req.headers, host: daemon.host } }, (r) => {
      res.writeHead(r.statusCode ?? 502, r.headers);
      r.pipe(res);
    });
    up.on("error", (e) => { res.writeHead(502); res.end(`daemon unreachable: ${e.message}`); });
    req.pipe(up);
    return;
  }
  const rel = decodeURIComponent(new URL(req.url, "http://x").pathname);
  let file = path.join(dist, rel);
  if (!file.startsWith(dist) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) file = path.join(dist, "index.html");
  if (path.extname(file) === ".html") {
    const html = fs.readFileSync(file, "utf8");
    const guard = guardScript();
    const injected = /<head[^>]*>/i.test(html) ? html.replace(/<head[^>]*>/i, (m) => m + guard) : guard + html;
    res.writeHead(200, { "content-type": "text/html" });
    res.end(injected);
    return;
  }
  res.writeHead(200, { "content-type": types[path.extname(file)] ?? "application/octet-stream" });
  fs.createReadStream(file).pipe(res);
});

// WebSocket upgrades are piped byte for byte to the daemon.
server.on("upgrade", (req, sock, head) => {
  const up = net.connect(Number(daemon.port), daemon.hostname, () => {
    const lines = [`${req.method} ${req.url} HTTP/1.1`];
    for (let i = 0; i < req.rawHeaders.length; i += 2) {
      const [k, v] = [req.rawHeaders[i], req.rawHeaders[i + 1]];
      lines.push(`${k}: ${k.toLowerCase() === "host" ? daemon.host : v}`);
    }
    up.write(lines.join("\r\n") + "\r\n\r\n");
    if (head.length) up.write(head);
    sock.pipe(up).pipe(sock);
  });
  const close = () => { sock.destroy(); up.destroy(); };
  up.on("error", close);
  sock.on("error", close);
});

server.listen(port, "127.0.0.1", () => console.log(`serve.mjs: app on http://127.0.0.1:${port}/ -> daemon ${daemon.origin} (allowed: ${[...allowed].join(", ")})`));
