// Quark's worker plugin for OpenCode, written by quarkd beside the worker's
// brief and named in the configuration Quark adds for that one launch
// (`opencode.rs`). It tells quarkd when a turn starts and ends
// (`QUARK_HOOK_URL`), and says `ready` once OpenCode has Quark's tools. The
// tools themselves come from quarkd's MCP server, which OpenCode calls
// directly. Rewritten on every launch; edits are lost.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const HOOK_URL = process.env.QUARK_HOOK_URL;
// quarkd puts this file's text in its log when `ready` does not come.
const PROBLEM_FILE = fileURLToPath(new URL("./problem", import.meta.url));
// Less than quarkd waits for `ready` (30 s), so the reason is there by then.
const TOOLS_WAIT_MS = 25_000;

const STARTED = "session.execution.started";
const ENDED = [
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
];
const ENQUEUED = "session.inbox.enqueued";
const DELIVERED = "session.inbox.delivered";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function post(name: string): Promise<void> {
  // quarkd records a call sent again under the same key once.
  const id = crypto.randomUUID();
  for (let attempt = 1; attempt <= 3; attempt++) {
    try {
      const res = await fetch(`${HOOK_URL}/${name}`, {
        method: "POST",
        headers: { "Idempotency-Key": id },
        signal: AbortSignal.timeout(5_000),
      });
      if (res.status < 500) return;
    } catch {
      // quarkd may be restarting.
    }
    await sleep(1_000 * attempt);
  }
}

// One at a time: a turn's end must not overtake its start.
let queue: Promise<void> = Promise.resolve();
function signal(name: string): void {
  queue = queue.then(() => post(name));
}

function problem(why: string): void {
  try {
    writeFileSync(PROBLEM_FILE, `${why}\n`, { mode: 0o600 });
  } catch {
    // quarkd still logs that the tools are missing, without the reason.
  }
}

async function waitForTools(ctx: any, stopped: () => boolean): Promise<void> {
  const deadline = Date.now() + TOOLS_WAIT_MS;
  let status: any;
  while (!stopped()) {
    try {
      const { data } = await ctx.mcp.list();
      status = data.find((s: any) => s.name === "quark")?.status;
    } catch (e) {
      status = { status: "unknown", error: String(e) };
    }
    if (status?.status === "connected") return signal("ready");
    if (status?.status === "failed" || Date.now() > deadline) break;
    await sleep(250);
  }
  if (stopped()) return;
  const why = [status?.status ?? "not configured", status?.error].filter(Boolean).join(": ");
  problem(`OpenCode has no connection to Quark's MCP server (${why})`);
}

export default {
  id: "quark-worker",
  async setup(ctx: any) {
    // OpenCode has read Quark's configuration. An `opencode` the worker runs itself is not
    // the worker, and must not signal turns in its name.
    if (ctx.options?.variable) delete process.env[ctx.options.variable];
    if (!HOOK_URL) return;

    let stop = false;
    let events: AsyncIterator<any> | undefined;
    // Sessions OpenCode starts for a subagent run inside the worker's turn.
    const nested = new Map<string, boolean>();
    const isNested = async (sessionID: string): Promise<boolean> => {
      let known = nested.get(sessionID);
      if (known === undefined) {
        try {
          const got = await ctx.session.get({ sessionID });
          known = Boolean((got?.data ?? got)?.parentID);
        } catch {
          return false;
        }
        nested.set(sessionID, known);
      }
      return known;
    };

    const follow = async () => {
      // Messages a person or Quark sent that the agent has yet to read.
      const messages = new Set<string>();
      // The message that opens a turn is read as part of its start.
      let opening = false;
      events = ctx.event
        .subscribe({ types: [STARTED, ...ENDED, ENQUEUED, DELIVERED] })
        [Symbol.asyncIterator]();
      for (;;) {
        const { value: event, done } = await events!.next();
        if (done) return;
        const { sessionID, inboxID, item } = event.data;
        if (event.type === ENQUEUED) {
          if (item?.type === "user") messages.add(inboxID);
          continue;
        }
        if (await isNested(sessionID)) continue;
        if (event.type === STARTED) {
          opening = true;
          signal("busy");
        } else if (event.type === DELIVERED) {
          // One read in the middle of a turn: quarkd marks the steering
          // message read.
          if (messages.delete(inboxID) && !opening) signal("busy");
          opening = false;
        } else {
          signal("turn_end");
        }
      }
    };
    void (async () => {
      while (!stop) {
        try {
          await follow();
        } catch {
          // Subscribed again below.
        }
        if (!stop) await sleep(1_000);
      }
    })();
    void waitForTools(ctx, () => stop);

    return () => {
      stop = true;
      void events?.return?.();
    };
  },
};
