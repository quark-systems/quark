// Quark's worker bridge for Pi, written by quarkd beside the worker's brief
// and loaded with `pi -e`. Pi has no MCP client, so this registers each tool
// of quarkd's worker MCP server (`QUARK_MCP_URL`) as a Pi tool and forwards
// the calls, and tells quarkd when the agent starts and ends a turn
// (`QUARK_HOOK_URL`). Rewritten on every launch; edits are lost.
import type { ExtensionAPI } from "@mariozechner/pi-coding-agent";
import { Type } from "typebox";

const MCP_URL = process.env.QUARK_MCP_URL;
const HOOK_URL = process.env.QUARK_HOOK_URL;
const TOKEN = process.env.QUARK_WORKER_TOKEN;
const authHeaders = TOKEN ? { Authorization: `Bearer ${TOKEN}` } : {};

let nextId = 1;

async function rpc(method: string, params: unknown, signal?: AbortSignal): Promise<any> {
  const res = await fetch(MCP_URL!, {
    method: "POST",
    headers: { "Content-Type": "application/json", Accept: "application/json", ...authHeaders },
    body: JSON.stringify({ jsonrpc: "2.0", id: nextId++, method, params }),
    signal,
  });
  if (!res.ok) throw new Error(`quarkd answered ${res.status} to ${method}`);
  const msg = await res.json();
  if (msg.error) throw new Error(msg.error.message ?? `${method} failed`);
  return msg.result;
}

async function tools(): Promise<any[]> {
  let last: unknown;
  for (let attempt = 0; attempt < 3; attempt++) {
    try {
      const signal = AbortSignal.timeout(5_000);
      await rpc(
        "initialize",
        {
          protocolVersion: "2025-06-18",
          capabilities: {},
          clientInfo: { name: "quark-pi-worker", version: "1" },
        },
        signal,
      );
      return (await rpc("tools/list", {}, signal)).tools ?? [];
    } catch (e) {
      last = e;
      await new Promise((r) => setTimeout(r, 1000 * (attempt + 1)));
    }
  }
  throw last;
}

async function signal(name: string): Promise<void> {
  if (!HOOK_URL) return;
  try {
    await fetch(`${HOOK_URL}/${name}`, { method: "POST", headers: { ...authHeaders }, signal: AbortSignal.timeout(5_000) });
  } catch {
    // Not retried: quarkd also reads the worker's screen and session log.
  }
}

export default async function (pi: ExtensionAPI) {
  let listed: any[] = [];
  let failure = "";
  if (MCP_URL) {
    try {
      listed = await tools();
    } catch (e) {
      failure = `Quark's tools are unavailable; use the status file instead: ${e}`;
    }
  }
  for (const tool of listed) {
    pi.registerTool({
      name: tool.name,
      label: tool.title ?? tool.name,
      description: tool.description ?? "",
      parameters: Type.Unsafe(tool.inputSchema ?? { type: "object", properties: {} }),
      async execute(_toolCallId, params, signal) {
        const result = await rpc("tools/call", { name: tool.name, arguments: params ?? {} }, signal);
        const content = (result.content ?? []).filter((c: any) => c.type === "text");
        if (result.isError) {
          throw new Error(content.map((c: any) => c.text).join("\n") || `${tool.name} failed`);
        }
        return { content, details: {} };
      },
    });
  }

  pi.on("session_start", async (_event, ctx) => {
    if (failure) ctx.ui.notify(failure, "error");
  });
  pi.on("agent_start", async () => signal("busy"));
  pi.on("agent_end", async () => signal("turn_end"));
}
