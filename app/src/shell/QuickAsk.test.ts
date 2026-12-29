import { afterEach, describe, expect, it, vi } from "vitest";
import { beginSignin, setDaemonUrl, DEFAULT_DAEMON } from "../api/client";
import { getState } from "../store";
import { isQuickAskOpen, quickAsk } from "./QuickAsk";

afterEach(() => {
  vi.unstubAllGlobals();
  setDaemonUrl(DEFAULT_DAEMON);
});

describe("quickAsk", () => {
  it("puts no side chat in the store and opens nothing when the sign-in changed while asking", async () => {
    let answer!: (r: Response) => void;
    vi.stubGlobal("fetch", vi.fn(() => new Promise<Response>((r) => { answer = r; })));
    const held = quickAsk("p1", "hello").catch((x) => x);
    await vi.waitFor(() => expect(answer).toBeDefined());
    beginSignin();
    answer(new Response(JSON.stringify({ id: "chat_late", project_id: "p1", title: "hello", state: "idle", archived: false, created_at: "t", updated_at: "t" }), {
      status: 200, headers: { "content-type": "application/json" },
    }));
    expect((await held).name).toBe("SigninMovedError");
    expect(getState().sideChats).toEqual({});
    expect(isQuickAskOpen()).toBe(false);
  });
});
