import { afterEach, describe, expect, it, vi } from "vitest";
import { beginSignin, setDaemonUrl, DEFAULT_DAEMON } from "./client";
import { followSideChatAnswer } from "./sideChats";

afterEach(() => {
  vi.unstubAllGlobals();
  setDaemonUrl(DEFAULT_DAEMON);
});

describe("followSideChatAnswer", () => {
  it("calls neither onText nor onDone after the sign-in changed in the middle of its stream", async () => {
    let ctl!: ReadableStreamDefaultController<Uint8Array>;
    const stream = new ReadableStream<Uint8Array>({
      start(c) { ctl = c; },
    });
    vi.stubGlobal("fetch", vi.fn(async () => new Response(stream, {
      status: 200, headers: { "content-type": "text/event-stream" },
    })));
    const onText = vi.fn();
    const onDone = vi.fn();
    const stop = followSideChatAnswer("chat1", onText, onDone);
    await vi.waitFor(() => expect(ctl).toBeDefined());
    const frame = (text: string) => new TextEncoder().encode(`data: ${JSON.stringify({ text })}\n\n`);
    ctl.enqueue(frame("first"));
    await vi.waitFor(() => expect(onText).toHaveBeenCalledWith("first"));
    beginSignin();
    ctl.enqueue(frame("second"));
    await new Promise((r) => setTimeout(r, 50));
    expect(onText).toHaveBeenCalledTimes(1);
    expect(onDone).not.toHaveBeenCalled();
    ctl.close();
    await new Promise((r) => setTimeout(r, 20));
    expect(onDone).not.toHaveBeenCalled();
    stop();
  });
});
